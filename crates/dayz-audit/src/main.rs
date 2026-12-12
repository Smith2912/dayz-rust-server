//! Offline evidence collector. This executable is not a game server.
mod body_audit;
mod config_audit;
mod guarded_body_audit;

use dayz_enforce::declarations::signatures::{self, DeclarationSurface, MemberSurface};
use dayz_enforce::declarations::{self as strict, Diagnostic, Limits, MemberSource, ParseStatus};
use dayz_pbo::{Archive, Package};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{Read, Write},
    ops::Range,
    path::PathBuf,
    process::ExitCode,
};

const MAX_BYTES: u64 = 512 * 1024 * 1024;
const USAGE: &str = "usage: dayz-audit <package.pbo> [member-name] [--declarations strict|signatures | --body INDEX | --guarded-body INDEX | --declared-query dotted.path]";

#[derive(Clone, Copy)]
enum Profile {
    Strict,
    Signatures,
}

enum Analysis {
    Declarations(Profile),
    Body(usize),
    GuardedBody(usize),
    DeclaredQuery(String),
}

#[derive(Serialize)]
struct MemberSummary<'a> {
    kind: &'static str,
    name: &'a str,
    span: Range<usize>,
}

#[derive(Serialize)]
struct DeclarationSummary<'a> {
    kind: &'static str,
    name: &'a str,
    span: Range<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    members: Option<Vec<MemberSummary<'a>>>,
}

#[derive(Serialize)]
struct DiagnosticSummary {
    span: Range<usize>,
    reason_debug: String,
    message: &'static str,
}

#[derive(Serialize)]
struct DeclarationAudit<'a> {
    schema: &'static str,
    profile: &'static str,
    source_path: String,
    package_sha256: String,
    package_sha256_origin: &'static str,
    package_bytes: usize,
    member_name: &'a str,
    member_index: usize,
    member_sha256: String,
    member_bytes: usize,
    range_convention: &'static str,
    status: &'static str,
    is_success: bool,
    declarations: Vec<DeclarationSummary<'a>>,
    diagnostics: Vec<DiagnosticSummary>,
}

fn name<'a>(bytes: &'a [u8], span: &Range<usize>) -> Result<&'a str, Box<dyn Error>> {
    Ok(std::str::from_utf8(
        bytes
            .get(span.clone())
            .ok_or("parser name range unavailable")?,
    )?)
}

fn strict_summaries<'a>(
    bytes: &'a [u8],
    declarations: &[strict::Declaration],
) -> Result<Vec<DeclarationSummary<'a>>, Box<dyn Error>> {
    declarations
        .iter()
        .map(|d| {
            let (kind, name_span, members) = match d {
                strict::Declaration::Class(c) => {
                    let members = c
                        .members
                        .iter()
                        .map(|m| {
                            let (kind, span) = match m {
                                strict::ClassMember::Field(f) => ("field", &f.name),
                                strict::ClassMember::Method(m) => ("method", &m.name),
                            };
                            Ok(MemberSummary {
                                kind,
                                name: name(bytes, span)?,
                                span: m.full().clone(),
                            })
                        })
                        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
                    ("class", &c.name, Some(members))
                }
                strict::Declaration::Enum(e) => ("enum", &e.name, None),
                strict::Declaration::Constant(c) => ("constant", &c.name, None),
            };
            Ok(DeclarationSummary {
                kind,
                name: name(bytes, name_span)?,
                span: d.full().clone(),
                members,
            })
        })
        .collect()
}

fn signature_summaries<'a>(
    bytes: &'a [u8],
    declarations: &[DeclarationSurface],
) -> Result<Vec<DeclarationSummary<'a>>, Box<dyn Error>> {
    declarations
        .iter()
        .map(|d| {
            let (kind, members) = match d {
                DeclarationSurface::Class(c) => {
                    let members = c
                        .members
                        .iter()
                        .map(|m| {
                            let (kind, span) = match m {
                                MemberSurface::Field(f) => ("field", &f.name),
                                MemberSurface::Callable(c) => ("method", &c.name),
                            };
                            Ok(MemberSummary {
                                kind,
                                name: name(bytes, span)?,
                                span: m.full().clone(),
                            })
                        })
                        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
                    ("class", Some(members))
                }
                DeclarationSurface::Enum(_) => ("enum", None),
                DeclarationSurface::Constant(_) => ("constant", None),
                DeclarationSurface::Function(_) => ("function", None),
                DeclarationSurface::TypeAlias(_) => ("alias", None),
            };
            Ok(DeclarationSummary {
                kind,
                name: name(bytes, d.name())?,
                span: d.full().clone(),
                members,
            })
        })
        .collect()
}

fn diagnostics(items: &[Diagnostic]) -> Vec<DiagnosticSummary> {
    items
        .iter()
        .map(|d| DiagnosticSummary {
            span: d.span.clone(),
            reason_debug: format!("{:?}", d.reason),
            message: d.message,
        })
        .collect()
}

fn status_name(status: ParseStatus) -> &'static str {
    match status {
        ParseStatus::ParsedSurface => "ParsedSurface",
        ParseStatus::NeedsPreprocessing => "NeedsPreprocessing",
        ParseStatus::UnsupportedSyntax => "UnsupportedSyntax",
        ParseStatus::LexicalError => "LexicalError",
        ParseStatus::MalformedDelimiters => "MalformedDelimiters",
        ParseStatus::LimitExceeded => "LimitExceeded",
    }
}

fn hex(hash: &[u8; 32]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut text = String::with_capacity(64);
    for byte in hash {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 15) as usize] as char);
    }
    text
}

fn declaration_audit(
    path: &std::path::Path,
    package: &Package,
    index: usize,
    digest: [u8; 32],
    profile: Profile,
    output: &mut impl Write,
) -> Result<ExitCode, Box<dyn Error>> {
    let source = MemberSource::from_package(package, index, digest)?;
    let member_name = source.name();
    let member_bytes = source.len();
    let member_sha256 = hex(source.member_sha256());
    let (profile, status, declarations, diagnostics) = match profile {
        Profile::Strict => {
            let r = strict::parse_declarations(source, Limits::default());
            (
                "StrictC2",
                r.status(),
                strict_summaries(r.source().bytes(), r.declarations())?,
                diagnostics(r.diagnostics()),
            )
        }
        Profile::Signatures => {
            let r = signatures::parse_signature_declarations(source, Limits::default());
            (
                "SignatureSurfaceV1",
                r.status(),
                signature_summaries(r.source().bytes(), r.declarations())?,
                diagnostics(r.diagnostics()),
            )
        }
    };
    let is_success = status == ParseStatus::ParsedSurface;
    let report = DeclarationAudit {
        schema: "dayz-audit.declarations.v1",
        profile,
        source_path: path.canonicalize()?.display().to_string(),
        package_sha256: hex(&digest),
        package_sha256_origin: "computed from opened package bytes; not authentication",
        package_bytes: package.bytes_len(),
        member_name,
        member_index: index,
        member_sha256,
        member_bytes,
        range_convention: "member-relative byte ranges; start inclusive, end exclusive",
        status: status_name(status),
        is_success,
        declarations,
        diagnostics,
    };
    serde_json::to_writer_pretty(&mut *output, &report)?;
    writeln!(output)?;
    Ok(if is_success {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    })
}

fn same_member_name(left: &str, right: &str) -> bool {
    fn normalized(b: u8) -> u8 {
        if b == b'\\' {
            b'/'
        } else {
            b.to_ascii_lowercase()
        }
    }
    left.bytes()
        .map(normalized)
        .eq(right.bytes().map(normalized))
}

#[derive(Serialize)]
struct Report<'a> {
    source_path: String,
    sha256: String,
    bytes: usize,
    entry_count: usize,
    archive: &'a Archive,
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().map(PathBuf::from).ok_or(USAGE)?;
    let member = args.next();
    let analysis = match args.next() {
        None => None,
        Some(flag) if flag == "--declarations" => {
            Some(Analysis::Declarations(match args.next().as_deref() {
                Some(p) if p == "strict" => Profile::Strict,
                Some(p) if p == "signatures" => Profile::Signatures,
                _ => return Err(USAGE.into()),
            }))
        }
        Some(flag) if flag == "--body" => {
            let index = args.next().ok_or(USAGE)?;
            let index = index.to_str().ok_or(USAGE)?.parse::<usize>()?;
            Some(Analysis::Body(index))
        }
        Some(flag) if flag == "--guarded-body" => {
            let index = args.next().ok_or(USAGE)?;
            let index = index.to_str().ok_or(USAGE)?.parse::<usize>()?;
            Some(Analysis::GuardedBody(index))
        }
        Some(flag) if flag == "--declared-query" => {
            let query = args.next().ok_or(USAGE)?;
            Some(Analysis::DeclaredQuery(
                query
                    .into_string()
                    .map_err(|_| "query path must be UTF-8")?,
            ))
        }
        Some(_) => return Err(USAGE.into()),
    };
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let file = File::open(&path)?;
    let config_mode = matches!(&analysis, Some(Analysis::DeclaredQuery(_)));
    let intake_limit = if config_mode {
        16 * 1024 * 1024
    } else {
        MAX_BYTES
    };
    if file.metadata()?.len() > intake_limit {
        if config_mode {
            return Err("package exceeds the 16 MiB declared-config audit limit".into());
        }
        return Err("package exceeds the current 512 MiB audit limit".into());
    }
    let mut data = Vec::new();
    file.take(intake_limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > intake_limit {
        return Err("package grew beyond the audit limit".into());
    }
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    if let Some(member) = member {
        let member = member.to_str().ok_or("member name must be UTF-8")?;
        if let Some(Analysis::DeclaredQuery(query)) = &analysis {
            if !same_member_name(member, "config.bin") {
                return Err("declared-query mode requires config.bin member".into());
            }
            return config_audit::audit(&path, data, query, &mut output);
        }
        if let Some(analysis) = analysis {
            let digest = Sha256::digest(&data).into();
            let package = Package::from_bytes(data)?;
            let index = package
                .archive()
                .entries
                .iter()
                .position(|entry| same_member_name(&entry.name, member))
                .ok_or("member not found")?;
            return match analysis {
                Analysis::Declarations(profile) => {
                    declaration_audit(&path, &package, index, digest, profile, &mut output)
                }
                Analysis::Body(definition_index) => body_audit::audit(
                    &path,
                    &package,
                    index,
                    digest,
                    definition_index,
                    &mut output,
                ),
                Analysis::GuardedBody(definition_index) => guarded_body_audit::audit(
                    &path,
                    &package,
                    index,
                    digest,
                    definition_index,
                    &mut output,
                ),
                Analysis::DeclaredQuery(_) => {
                    Err("declared-query dispatch invariant failed".into())
                }
            };
        } else {
            let package = Package::from_bytes(data)?;
            output.write_all(package.stored_member(member)?)?;
        }
    } else {
        let sha256 = format!("{:x}", Sha256::digest(&data));
        let package = Package::from_bytes(data)?;
        let archive = package.archive();
        let report = Report {
            source_path: path.canonicalize()?.display().to_string(),
            sha256,
            bytes: package.bytes_len(),
            entry_count: archive.entries.len(),
            archive,
        };
        serde_json::to_writer_pretty(&mut output, &report)?;
        writeln!(output)?;
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("dayz-audit: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
