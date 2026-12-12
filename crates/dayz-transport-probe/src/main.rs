//! Manual qualification tool. Compilation never runs its socket scenario.

use std::{env, io, process::ExitCode};

#[cfg(windows)]
mod windows;

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    if arguments.len() == 1 && arguments[0] == "--help" {
        println!(
            "dayz-transport-probe --run-loopback\n\
            Explicitly opens two ephemeral IPv4 loopback UDP sockets.\n\
            Fixed receive qualification only; no DayZ server or compatibility proof."
        );
        return ExitCode::SUCCESS;
    }
    if arguments.len() != 1 || arguments[0] != "--run-loopback" {
        eprintln!("No scenario started. Usage: dayz-transport-probe --run-loopback");
        return ExitCode::from(2);
    }
    // Every socket operation is downstream of the exact explicit argument gate.
    let (report, passed) = run_requested_scenario();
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

#[cfg(windows)]
fn run_requested_scenario() -> (serde_json::Value, bool) {
    use std::time::Instant;
    let started = Instant::now();
    let mut cases = Vec::new();
    let result = windows::scenario(started, &mut cases);
    let passed = result.is_ok();
    (
        serde_json::json!({
            "schema": "dayz-transport-probe.v1",
            "scope": "Windows IPv4 loopback receive adapter only",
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

#[cfg(not(windows))]
fn run_requested_scenario() -> (serde_json::Value, bool) {
    (
        serde_json::json!({
            "schema": "dayz-transport-probe.v1",
            "status": "unsupported",
            "reason": "The real N6 adapter is Windows-only; no socket operations attempted",
            "run_requested": true,
            "dayz_compatibility_proven": false
        }),
        false,
    )
}
