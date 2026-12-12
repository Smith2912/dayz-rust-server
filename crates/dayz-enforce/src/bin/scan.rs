use dayz_enforce::{position, tokenize};
use dayz_pbo::Package;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    error::Error,
    fs::File,
    io::{Read, Write},
    path::PathBuf,
};

#[derive(Serialize)]
struct Failure {
    member: String,
    byte: Option<usize>,
    line: Option<usize>,
    byte_column: Option<usize>,
    reason: String,
}
#[derive(Serialize)]
struct Report {
    source: String,
    sha256: String,
    scripts: usize,
    scripts_tokenized: usize,
    source_bytes_tokenized: usize,
    tokens: usize,
    modules: BTreeMap<String, usize>,
    failures: Vec<Failure>,
    limitations: Vec<&'static str>,
}

fn run() -> Result<bool, Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: dayz-enforce-scan <scripts.pbo>")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let mut data = Vec::new();
    File::open(&path)?
        .take(512 * 1024 * 1024 + 1)
        .read_to_end(&mut data)?;
    if data.len() > 512 * 1024 * 1024 {
        return Err("package exceeds 512 MiB scan limit".into());
    }
    let sha256 = format!("{:x}", Sha256::digest(&data));
    let package = Package::from_bytes(data)?;
    let archive = package.archive();
    let mut report = Report {
        source: path.canonicalize()?.display().to_string(),
        sha256,
        scripts: 0,
        scripts_tokenized: 0,
        source_bytes_tokenized: 0,
        tokens: 0,
        modules: BTreeMap::new(),
        failures: Vec::new(),
        limitations: vec![
            "Lossless lexical coverage only; no syntax/type validation, preprocessor evaluation, code generation, VM execution, or native ABI binding.",
            "Quoted payloads and numeric suffixes remain raw; punctuation is emitted per byte. Source columns are byte columns.",
            "Non-ASCII bytes are retained in comments/quoted payloads; non-ASCII identifiers and compressed members are unsupported.",
        ],
    };
    for (index, entry) in archive.entries.iter().enumerate() {
        if !entry.name.to_ascii_lowercase().ends_with(".c") {
            continue;
        }
        report.scripts += 1;
        let bytes = match package.stored_member_at(index) {
            Ok(bytes) => bytes,
            Err(error) => {
                report.failures.push(Failure {
                    member: entry.name.clone(),
                    byte: None,
                    line: None,
                    byte_column: None,
                    reason: error.to_string(),
                });
                continue;
            }
        };
        match tokenize(bytes) {
            Ok(tokens) => {
                let mut cursor = 0;
                for token in &tokens {
                    if token.span.start != cursor
                        || token.span.end <= cursor
                        || token.span.end > bytes.len()
                    {
                        return Err("lossless span invariant failed".into());
                    }
                    cursor = token.span.end;
                }
                if cursor != bytes.len() {
                    return Err("source bytes omitted by tokenizer".into());
                }
                report.scripts_tokenized += 1;
                report.source_bytes_tokenized += bytes.len();
                report.tokens += tokens.len();
                *report
                    .modules
                    .entry(
                        entry
                            .name
                            .split(['\\', '/'])
                            .next()
                            .unwrap_or("")
                            .to_owned(),
                    )
                    .or_default() += 1;
            }
            Err(error) => {
                let pos = position(bytes, error.offset);
                report.failures.push(Failure {
                    member: entry.name.clone(),
                    byte: Some(error.offset),
                    line: pos.map(|p| p.0),
                    byte_column: pos.map(|p| p.1),
                    reason: error.to_string(),
                });
            }
        }
    }
    let clean = report.failures.is_empty();
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report)?;
    writeln!(stdout)?;
    Ok(clean)
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::from(2),
        Err(error) => {
            eprintln!("dayz-enforce-scan: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
