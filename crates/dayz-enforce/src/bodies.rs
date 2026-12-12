//! Opt-in, source-bound BodySurfaceV1 syntax. No type checking or execution.
//!
//! Whole-source token allocation is bounded by admitted bytes, not incrementally
//! by max_tokens: the existing tokenizer returns a Vec before token admission.
//! Only an actual immutable successful C4 report can select a definition body.
use crate::ErrorKind;
use crate::declarations::{MemberSource, ParseStatus, signatures::SignatureReport};
use std::ops::Range;

pub mod conditionals;
mod core;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyProfile {
    BodySurfaceV1,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyLimits {
    pub max_bytes: usize,
    pub max_tokens: usize,
    pub max_nodes: usize,
    pub max_depth: usize,
    pub max_diagnostics: usize,
}
impl Default for BodyLimits {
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
pub enum BodyStatus {
    ParsedBody,
    UnsupportedBodySyntax,
    MalformedBody,
    InvalidSelection,
    ResourceLimit,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyLimitKind {
    Bytes,
    Tokens,
    Nodes,
    Depth,
    Diagnostics,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyDiagnosticReason {
    SourceNotParsed(ParseStatus),
    SelectionOutOfRange,
    InvalidBodyRange,
    Lexical(ErrorKind),
    Unsupported,
    Malformed,
    Limit(BodyLimitKind),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyDiagnostic {
    pub span: Range<usize>,
    pub reason: BodyDiagnosticReason,
    pub message: &'static str,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub span: Range<usize>,
    pub statements: Vec<Statement>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Statement {
    Return {
        span: Range<usize>,
        keyword: Range<usize>,
        value: Expression,
        semicolon: Range<usize>,
    },
    Assign {
        span: Range<usize>,
        target: Range<usize>,
        equals: Range<usize>,
        value: Expression,
        semicolon: Range<usize>,
    },
    Local {
        span: Range<usize>,
        type_name: Range<usize>,
        name: Range<usize>,
        equals: Range<usize>,
        value: Expression,
        semicolon: Range<usize>,
    },
    ExprStmt {
        span: Range<usize>,
        call: Call,
        semicolon: Range<usize>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expression {
    Name { span: Range<usize> },
    Call(Call),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub span: Range<usize>,
    pub callee: Range<usize>,
    pub open: Range<usize>,
    pub args: Vec<Expression>,
    pub commas: Vec<Range<usize>>,
    pub close: Range<usize>,
}

#[derive(Debug)]
pub struct BodyReport<'r, 'p> {
    report: &'r SignatureReport<'p>,
    definition_index: usize,
    status: BodyStatus,
    span: Option<Range<usize>>,
    body: Option<Block>,
    diagnostics: Vec<BodyDiagnostic>,
    nodes: usize,
    depth: usize,
}
impl<'r, 'p> BodyReport<'r, 'p> {
    pub fn profile(&self) -> BodyProfile {
        BodyProfile::BodySurfaceV1
    }
    pub fn status(&self) -> BodyStatus {
        self.status
    }
    pub fn is_success(&self) -> bool {
        self.status == BodyStatus::ParsedBody
    }
    pub fn source(&self) -> &MemberSource<'p> {
        self.report.source()
    }
    pub fn definition_index(&self) -> usize {
        self.definition_index
    }
    pub fn body_span(&self) -> Option<&Range<usize>> {
        self.span.as_ref()
    }
    pub fn body(&self) -> Option<&Block> {
        self.body.as_ref()
    }
    pub fn diagnostics(&self) -> &[BodyDiagnostic] {
        &self.diagnostics
    }
    pub fn node_count(&self) -> usize {
        self.nodes
    }
    pub fn max_depth(&self) -> usize {
        self.depth
    }
    fn reject(&mut self, status: BodyStatus, diagnostic: BodyDiagnostic, limit: usize) {
        self.status = status;
        if limit > 0 {
            self.diagnostics.push(diagnostic);
        }
    }
}

/// Parse the unchanged NamesOnly profile through the fixed shared core.
pub fn parse_definition_body<'r, 'p>(
    report: &'r SignatureReport<'p>,
    definition_index: usize,
    limits: BodyLimits,
) -> BodyReport<'r, 'p> {
    let outcome = core::parse(report, definition_index, limits, core::Mode::NamesOnly);
    let mut result = BodyReport {
        report,
        definition_index,
        status: outcome.status,
        span: outcome.span,
        body: None,
        diagnostics: outcome.diagnostics,
        nodes: 0,
        depth: 0,
    };
    if let Some(tree) = outcome.body {
        match lower_block(tree) {
            Ok(body) => {
                result.body = Some(body);
                result.nodes = outcome.nodes;
                result.depth = outcome.depth;
            }
            Err(error) => {
                result.reject(
                    BodyStatus::UnsupportedBodySyntax,
                    error,
                    limits.max_diagnostics,
                );
            }
        }
    }
    result
}

// The core checks final depth before publication (hard128). Consuming conversion
// is linear and uses no source rescans/caller-budget reserves. Old/new range-owned
// nodes/vectors coexist transiently, bounded by actual admitted syntax nodes.
fn adapter_error(span: Range<usize>) -> BodyDiagnostic {
    BodyDiagnostic {
        span,
        reason: BodyDiagnosticReason::Unsupported,
        message: "unexpected guarded construct in NamesOnly conversion",
    }
}
fn lower_block(b: conditionals::Block) -> Result<Block, BodyDiagnostic> {
    let statements = b
        .statements
        .into_iter()
        .map(lower_statement)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Block {
        span: b.span,
        statements,
    })
}
fn lower_statement(s: conditionals::Statement) -> Result<Statement, BodyDiagnostic> {
    use conditionals::Statement as S;
    Ok(match s {
        S::Return {
            span,
            keyword,
            value,
            semicolon,
        } => Statement::Return {
            span,
            keyword,
            value: lower_expression(value)?,
            semicolon,
        },
        S::Assign {
            span,
            target,
            equals,
            value,
            semicolon,
        } => Statement::Assign {
            span,
            target,
            equals,
            value: lower_expression(value)?,
            semicolon,
        },
        S::Local {
            span,
            type_name,
            name,
            equals,
            value,
            semicolon,
        } => Statement::Local {
            span,
            type_name,
            name,
            equals,
            value: lower_expression(value)?,
            semicolon,
        },
        S::ExprStmt {
            span,
            call,
            semicolon,
        } => Statement::ExprStmt {
            span,
            call: lower_call(call)?,
            semicolon,
        },
        S::If { span, .. } => return Err(adapter_error(span)),
    })
}
fn lower_expression(e: conditionals::Expression) -> Result<Expression, BodyDiagnostic> {
    use conditionals::Expression as E;
    Ok(match e {
        E::Name { span } => Expression::Name { span },
        E::Call(c) => Expression::Call(lower_call(c)?),
        E::Boolean { span } | E::Decimal { span } | E::CompareGe { span, .. } => {
            return Err(adapter_error(span));
        }
    })
}
fn lower_call(c: conditionals::Call) -> Result<Call, BodyDiagnostic> {
    let args = c
        .args
        .into_iter()
        .map(lower_expression)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Call {
        span: c.span,
        callee: c.callee,
        open: c.open,
        args,
        commas: c.commas,
        close: c.close,
    })
}

#[cfg(test)]
mod adapter_tests {
    use super::*;
    #[test]
    fn guarded_nodes_are_defensively_rejected_without_panics() {
        assert!(lower_expression(conditionals::Expression::Boolean { span: 0..4 }).is_err());
        assert!(lower_expression(conditionals::Expression::Decimal { span: 0..1 }).is_err());
        assert!(
            lower_expression(conditionals::Expression::CompareGe {
                span: 0..4,
                left: Box::new(conditionals::Expression::Name { span: 0..1 }),
                operator: 1..3,
                right: Box::new(conditionals::Expression::Name { span: 3..4 })
            })
            .is_err()
        );
        let b = conditionals::Block {
            span: 0..8,
            statements: vec![conditionals::Statement::If {
                span: 1..7,
                keyword: 1..3,
                open: 3..4,
                condition: conditionals::Expression::Name { span: 4..5 },
                close: 5..6,
                then_block: conditionals::Block {
                    span: 6..7,
                    statements: vec![],
                },
            }],
        };
        assert!(lower_block(b).is_err());
    }
}
