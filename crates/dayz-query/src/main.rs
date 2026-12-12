use dayz_query::{MAX_DATAGRAM, decode_reply};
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
    reply: dayz_query::Reply,
    limitations: [&'static str; 2],
}
fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let path = args
        .next()
        .map(PathBuf::from)
        .ok_or("usage: dayz-query <captured-datagram.bin>")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let mut data = Vec::new();
    File::open(&path)?
        .take(MAX_DATAGRAM as u64 + 1)
        .read_to_end(&mut data)?;
    let reply = decode_reply(&data)?;
    let report = Report {
        source: path.canonicalize()?.display().to_string(),
        bytes: data.len(),
        sha256: format!("{:x}", Sha256::digest(&data)),
        reply,
        limitations: [
            "One unsplit A2S_INFO/challenge datagram only; no game handshake or Steam authentication.",
            "Offline decoding only; no sockets, listener, simulation or gameplay acceptance.",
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
            eprintln!("dayz-query: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
