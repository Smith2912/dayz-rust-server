use dayz_query::probe::probe_info;
use serde::Serialize;
use std::{error::Error, io::Write, net::SocketAddr, time::Duration};

#[derive(Serialize)]
struct Report {
    result: dayz_query::probe::ProbeResult,
    limitations: [&'static str; 2],
}
fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let peer: SocketAddr = args
        .next()
        .ok_or("usage: dayz-query-probe <loopback-ip:query-port> [budget-ms]")?
        .parse()?;
    let budget_ms: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(2000);
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let report = Report {
        result: probe_info(peer, Duration::from_millis(budget_ms))?,
        limitations: [
            "Public query metadata only; no DayZ game connection or Steam authentication.",
            "Loopback destination required; IPv4 connect hint requires an advertised game port. No listener or gameplay is implemented.",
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
            eprintln!("dayz-query-probe: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
