use dayz_query::{
    MAX_DATAGRAM,
    rules::{DayzMetadata, Rules, decode_dayz_v2, decode_rules},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs::File,
    io::{Read, Write},
    path::PathBuf,
};

#[derive(Serialize)]
struct Report {
    source: String,
    bytes: usize,
    sha256: String,
    rules: Rules,
    dayz: DayzMetadata,
    limitations: [&'static str; 2],
}
fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: dayz-query-rules <captured-rules-datagram.bin>")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let mut data = Vec::new();
    File::open(&path)?
        .take(MAX_DATAGRAM as u64 + 1)
        .read_to_end(&mut data)?;
    let rules = decode_rules(&data)?;
    let dayz = decode_dayz_v2(&rules)?;
    let report = Report {
        source: path.canonicalize()?.display().to_string(),
        bytes: data.len(),
        sha256: format!("{:x}", Sha256::digest(&data)),
        rules,
        dayz,
        limitations: [
            "Unsplit RULES and DayZ browser v2 with zero flags/DLC mask only; no dependency installation or signature authentication.",
            "Advertised mod/signature metadata does not by itself explain a client verification warning or prove login/gameplay compatibility.",
        ],
    };
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report)?;
    writeln!(stdout)?;
    Ok(())
}
fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("dayz-query-rules: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
