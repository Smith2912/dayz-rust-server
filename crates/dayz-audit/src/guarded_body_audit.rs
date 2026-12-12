//! Explicit offline consumer of the guarded-body syntax profile.
use dayz_enforce::{
    bodies::{
        BodyLimits, BodyStatus,
        conditionals::{self, Block, Call, ConditionalProfile, Expression, Statement},
    },
    declarations::{Limits, MemberSource, signatures},
};
use dayz_pbo::Package;
use serde_json::{Value, json};
use std::{error::Error, io::Write, ops::Range, path::Path, process::ExitCode};

fn leaf(bytes: &[u8], span: &Range<usize>) -> Result<Value, Box<dyn Error>> {
    Ok(json!({"span": span, "text": super::name(bytes, span)?}))
}

fn call(bytes: &[u8], value: &Call) -> Result<Value, Box<dyn Error>> {
    let args = value
        .args
        .iter()
        .map(|arg| expression(bytes, arg))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({
        "kind": "Call", "span": value.span,
        "callee": leaf(bytes, &value.callee)?, "open": value.open,
        "args": args, "commas": value.commas, "close": value.close
    }))
}

fn expression(bytes: &[u8], value: &Expression) -> Result<Value, Box<dyn Error>> {
    match value {
        Expression::Name { span } => Ok(json!({
            "kind": "Name", "span": span, "text": super::name(bytes, span)?
        })),
        Expression::Call(value) => call(bytes, value),
        Expression::Boolean { span } => Ok(json!({
            "kind": "Boolean", "span": span, "text": super::name(bytes, span)?
        })),
        Expression::Decimal { span } => Ok(json!({
            "kind": "Decimal", "span": span, "text": super::name(bytes, span)?
        })),
        Expression::CompareGe {
            span,
            left,
            operator,
            right,
        } => Ok(json!({
            "kind": "CompareGe", "span": span, "left": expression(bytes, left)?,
            "operator": operator, "right": expression(bytes, right)?
        })),
    }
}

fn statement(bytes: &[u8], value: &Statement) -> Result<Value, Box<dyn Error>> {
    Ok(match value {
        Statement::Return {
            span,
            keyword,
            value,
            semicolon,
        } => json!({
            "kind": "Return", "span": span, "keyword": keyword,
            "value": expression(bytes, value)?, "semicolon": semicolon
        }),
        Statement::Assign {
            span,
            target,
            equals,
            value,
            semicolon,
        } => json!({
            "kind": "Assign", "span": span, "target": leaf(bytes, target)?,
            "equals": equals, "value": expression(bytes, value)?, "semicolon": semicolon
        }),
        Statement::Local {
            span,
            type_name,
            name,
            equals,
            value,
            semicolon,
        } => json!({
            "kind": "Local", "span": span, "type_name": leaf(bytes, type_name)?,
            "name": leaf(bytes, name)?, "equals": equals,
            "value": expression(bytes, value)?, "semicolon": semicolon
        }),
        Statement::If {
            span,
            keyword,
            open,
            condition,
            close,
            then_block,
        } => json!({
            "kind": "If", "span": span, "keyword": keyword, "open": open,
            "condition": expression(bytes, condition)?, "close": close,
            "then_block": block(bytes, then_block)?
        }),
        Statement::ExprStmt {
            span,
            call: value,
            semicolon,
        } => json!({
            "kind": "ExprStmt", "span": span, "call": call(bytes, value)?,
            "semicolon": semicolon
        }),
    })
}

fn block(bytes: &[u8], value: &Block) -> Result<Value, Box<dyn Error>> {
    let statements = value
        .statements
        .iter()
        .map(|value| statement(bytes, value))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(json!({"kind": "Block", "span": value.span, "statements": statements}))
}

fn status_name(value: BodyStatus) -> &'static str {
    match value {
        BodyStatus::ParsedBody => "ParsedBody",
        BodyStatus::UnsupportedBodySyntax => "UnsupportedBodySyntax",
        BodyStatus::MalformedBody => "MalformedBody",
        BodyStatus::InvalidSelection => "InvalidSelection",
        BodyStatus::ResourceLimit => "ResourceLimit",
    }
}

pub(super) fn audit(
    path: &Path,
    package: &Package,
    index: usize,
    digest: [u8; 32],
    definition_index: usize,
    output: &mut impl Write,
) -> Result<ExitCode, Box<dyn Error>> {
    let source = MemberSource::from_package(package, index, digest)?;
    let signatures = signatures::parse_signature_declarations(source, Limits::default());
    let limits = BodyLimits {
        max_bytes: 1_048_576,
        max_tokens: 300_000,
        max_nodes: 4_096,
        max_depth: 32,
        max_diagnostics: 1,
    };
    let result =
        conditionals::parse_conditional_definition_body(&signatures, definition_index, limits);
    let source = result.source();
    let profile = match result.profile() {
        ConditionalProfile::GuardedBodyV1 => "GuardedBodyV1",
    };
    let tree = result
        .body()
        .map(|tree| block(source.bytes(), tree))
        .transpose()?;
    let diagnostics = result
        .diagnostics()
        .iter()
        .map(|item| {
            json!({
                "span": item.span, "reason_debug": format!("{:?}", item.reason),
                "message": item.message
            })
        })
        .collect::<Vec<_>>();
    let report = json!({
        "schema": "dayz-audit.guarded-body.v1",
        "profile": profile,
        "declaration_profile": "SignatureSurfaceV1",
        "source_path": path.canonicalize()?.display().to_string(),
        "package_sha256": super::hex(&digest),
        "package_sha256_origin": "computed from opened package bytes; not authentication",
        "package_bytes": package.bytes_len(),
        "member_name": source.name(), "member_index": source.directory_index(),
        "member_sha256": super::hex(source.member_sha256()), "member_bytes": source.len(),
        "range_convention": "member-relative byte ranges; start inclusive, end exclusive",
        "definition_index": result.definition_index(), "body_span": result.body_span(),
        "source_status": super::status_name(signatures.status()),
        "status": status_name(result.status()), "is_success": result.is_success(),
        "node_count": result.node_count(), "max_depth": result.max_depth(),
        "limits": {"max_bytes": limits.max_bytes, "max_tokens": limits.max_tokens,
            "max_nodes": limits.max_nodes, "max_depth": limits.max_depth,
            "max_diagnostics": limits.max_diagnostics},
        "body": tree, "diagnostics": diagnostics
    });
    serde_json::to_writer_pretty(&mut *output, &report)?;
    writeln!(output)?;
    Ok(if result.is_success() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}
