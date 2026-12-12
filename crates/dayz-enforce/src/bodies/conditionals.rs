//! Explicit GuardedBodyV1 syntax, not branch/numeric/type evaluation.
use super::core;
pub use super::{BodyDiagnostic, BodyDiagnosticReason, BodyLimitKind, BodyLimits, BodyStatus};
use crate::declarations::{MemberSource, signatures::SignatureReport};
use std::ops::Range;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConditionalProfile {
    GuardedBodyV1,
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
    If {
        span: Range<usize>,
        keyword: Range<usize>,
        open: Range<usize>,
        condition: Expression,
        close: Range<usize>,
        then_block: Block,
    },
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expression {
    Name {
        span: Range<usize>,
    },
    Call(Call),
    Boolean {
        span: Range<usize>,
    },
    Decimal {
        span: Range<usize>,
    },
    CompareGe {
        span: Range<usize>,
        left: Box<Expression>,
        operator: Range<usize>,
        right: Box<Expression>,
    },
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
pub struct ConditionalReport<'r, 'p> {
    report: &'r SignatureReport<'p>,
    definition_index: usize,
    status: BodyStatus,
    span: Option<Range<usize>>,
    body: Option<Block>,
    diagnostics: Vec<BodyDiagnostic>,
    nodes: usize,
    depth: usize,
}
impl<'r, 'p> ConditionalReport<'r, 'p> {
    pub fn profile(&self) -> ConditionalProfile {
        ConditionalProfile::GuardedBodyV1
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
}
pub fn parse_conditional_definition_body<'r, 'p>(
    report: &'r SignatureReport<'p>,
    definition_index: usize,
    limits: BodyLimits,
) -> ConditionalReport<'r, 'p> {
    let outcome = core::parse(
        report,
        definition_index,
        limits,
        core::Mode::GuardedConditionals,
    );
    ConditionalReport {
        report,
        definition_index,
        status: outcome.status,
        span: outcome.span,
        body: outcome.body,
        diagnostics: outcome.diagnostics,
        nodes: outcome.nodes,
        depth: outcome.depth,
    }
}
