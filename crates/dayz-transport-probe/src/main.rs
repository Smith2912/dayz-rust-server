//! Manual qualification tool. Compilation never runs its socket scenario.

use std::{
    env, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    process::ExitCode,
};

#[cfg(any(windows, target_os = "linux"))]
mod windows;

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    if arguments.len() == 1 && arguments[0] == "--help" {
        println!(
            "dayz-transport-probe --run-loopback | --run-loopback-v6\n\
            Explicitly opens two ephemeral IPv4 or IPv6 loopback UDP sockets.\n\
            Fixed receive qualification only; no DayZ server or compatibility proof."
        );
        return ExitCode::SUCCESS;
    }
    let ip = match arguments.as_slice() {
        [arg] if arg == "--run-loopback" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        [arg] if arg == "--run-loopback-v6" => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => {
            eprintln!(
                "No scenario started. Usage: dayz-transport-probe --run-loopback | --run-loopback-v6"
            );
            return ExitCode::from(2);
        }
    };
    let (report, passed) = run_requested_scenario(ip);
    if let Err(error) = serde_json::to_writer_pretty(io::stdout().lock(), &report) {
        eprintln!("failed to write qualification report: {error}");
        return ExitCode::FAILURE;
    }
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn run_requested_scenario(ip: IpAddr) -> (serde_json::Value, bool) {
    use std::time::Instant;
    let started = Instant::now();
    let mut cases = Vec::new();
    let result = windows::scenario(started, ip, &mut cases);
    let passed = result.is_ok();
    (
        serde_json::json!({
            "schema": "dayz-transport-probe.v1",
            "scope": if ip.is_ipv6() { "IPv6 loopback receive adapter only" } else { "IPv4 loopback receive adapter only" },
            "status": if passed { "passed" } else { "failed" },
            "run_requested": true,
            "polling_deadline_seconds": 5,
            "hard_process_deadline": false,
            "elapsed_seconds": started.elapsed().as_secs_f64(),
            "cases": cases,
            "failure": result.err(),
            "dayz_compatibility_proven": false,
            "performance_measured": false
        }),
        passed,
    )
}

#[cfg(not(any(windows, target_os = "linux")))]
fn run_requested_scenario(_ip: IpAddr) -> (serde_json::Value, bool) {
    (
        serde_json::json!({
            "schema": "dayz-transport-probe.v1",
            "status": "unsupported",
            "reason": "This OS is unsupported; no socket operations attempted",
            "run_requested": true,
            "dayz_compatibility_proven": false
        }),
        false,
    )
}
