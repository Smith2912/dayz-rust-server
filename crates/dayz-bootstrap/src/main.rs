use dayz_enforce::mission_entry::{
    MissionExecutionStatus, MissionLimits, MissionPrepareLimits, factory::FactoryLimits,
};
use dayz_world::DisposableWorld;
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

fn write_report(writer: &mut impl Write, report: &impl serde::Serialize) -> io::Result<()> {
    let json = serde_json::to_vec(report).map_err(io::Error::other)?;
    writer.write_all(&json)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn diagnostic(writer: &mut impl Write, message: &str) {
    let _ = writeln!(writer, "{message}");
    let _ = writer.flush();
}

fn main() -> ExitCode {
    let all: Vec<_> = std::env::args_os().skip(1).collect();
    if all.len() != 3 && all.first().is_some_and(|arg| arg == "alpha-lifecycle") {
        return alpha_lifecycle(
            &all[1..],
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
        );
    }
    if all.len() != 3 && all.first().is_some_and(|arg| arg == "alpha-mission") {
        return alpha_mission(
            &all[1..],
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
        );
    }
    // Preserve the existing three-positional-file interpretation, including a
    // bin file named after a subcommand, just as simulate-date does below.
    if all.len() != 3 && all.first().is_some_and(|arg| arg == "alpha-preflight") {
        return alpha_preflight(
            &all[1..],
            &mut io::stdout().lock(),
            &mut io::stderr().lock(),
        );
    }
    if all.len() != 3 && all.first().is_some_and(|arg| arg == "simulate-date") {
        return simulate_date(&all[1..]);
    }
    let mut args = all.into_iter();
    let (Some(bin), Some(scripts), Some(mission), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        diagnostic(
            &mut io::stderr().lock(),
            "usage: dayz-bootstrap <bin.pbo> <scripts.pbo> <mission-init.c>",
        );
        return ExitCode::from(2);
    };
    match dayz_bootstrap::preflight_files(Path::new(&bin), Path::new(&scripts), Path::new(&mission))
    {
        Ok(report) => {
            if write_report(&mut io::stdout().lock(), &report).is_ok() {
                ExitCode::SUCCESS
            } else {
                diagnostic(&mut io::stderr().lock(), "report output failed");
                ExitCode::from(1)
            }
        }
        Err(err) => {
            diagnostic(
                &mut io::stderr().lock(),
                &format!("preflight rejected: {err}"),
            );
            ExitCode::from(1)
        }
    }
}

/// Finite Rust service initialization, with no native callbacks or listener.
fn alpha_lifecycle(
    args: &[std::ffi::OsString],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    let [bin, scripts, mission_path, world, ticks, elapsed] = args else {
        diagnostic(
            stderr,
            "usage: dayz-bootstrap alpha-lifecycle <bin.pbo> <scripts.pbo> <mission-init.c> <worlds.pbo> <ticks:1..64> <elapsed-ms:0..60000>",
        );
        return ExitCode::from(2);
    };
    let parse = |v: &std::ffi::OsString| v.to_str().and_then(|s| s.parse::<u64>().ok());
    let (Some(ticks @ 1..=64), Some(elapsed @ 0..=60_000)) = (parse(ticks), parse(elapsed)) else {
        diagnostic(
            stderr,
            "alpha lifecycle tick count or elapsed limit rejected",
        );
        return ExitCode::from(2);
    };
    let result = (|| -> Result<_, String> {
        let inputs = dayz_bootstrap::alpha_inputs::AlphaInputs::load_files(
            Path::new(bin),
            Path::new(scripts),
            Path::new(mission_path),
        )
        .map_err(|e| e.to_string())?;
        let input_receipt = serde_json::to_value(inputs.report()).map_err(|e| e.to_string())?;
        let mission = dayz_bootstrap::alpha_mission::AlphaMission::start(inputs, Path::new(world))
            .map_err(|e| e.to_string())?;
        let mut service = dayz_bootstrap::owned_lifecycle::OwnedMissionLifecycle::new(mission);
        let owned = service.snapshot();
        if let Err(error) = service.initialize(
            dayz_world::wrp32::Limits::default(),
            &std::sync::atomic::AtomicBool::new(false),
        ) {
            let _ = service.shutdown();
            return Err(format!("Rust service initialization failed: {error:?}"));
        }
        let initialized = service.snapshot();
        if let Err(error) = service.start() {
            let _ = service.shutdown();
            return Err(format!("Rust service start failed: {error:?}"));
        }
        let started = service.snapshot();
        for _ in 0..ticks {
            if let Err(error) = service.tick(elapsed) {
                let _ = service.shutdown();
                return Err(format!("Rust service tick failed: {error:?}"));
            }
        }
        let last_tick = service.snapshot();
        let stopped = service.shutdown();
        Ok(serde_json::json!({
            "profile": "alpha-owned-mission-lifecycle-v1",
            "target_build": "1.30.164446.90",
            "requested_ticks": ticks, "elapsed_per_tick_ms": elapsed,
            "inputs": input_receipt, "owned": owned, "initialized": initialized,
            "started": started, "last_tick": last_tick, "stopped": stopped,
            "server_ready": false,
            "native_mission_execution_qualified": false,
            "terrain_coordinates_qualified": false,
        }))
    })();
    match result {
        Ok(report) => match write_report(stdout, &report) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                diagnostic(stderr, "alpha lifecycle report output failed");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            diagnostic(stderr, &format!("alpha lifecycle rejected: {error}"));
            ExitCode::from(1)
        }
    }
}

/// Finite offline lifecycle: never binds a socket or reports client readiness.
fn alpha_mission(
    args: &[std::ffi::OsString],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    let [bin, scripts, mission_path, world, ticks, elapsed] = args else {
        diagnostic(
            stderr,
            "usage: dayz-bootstrap alpha-mission <bin.pbo> <scripts.pbo> <mission-init.c> <worlds.pbo> <ticks:1..64> <elapsed-ms:0..60000>",
        );
        return ExitCode::from(2);
    };
    let parse = |value: &std::ffi::OsString| value.to_str().and_then(|s| s.parse::<u64>().ok());
    let (Some(ticks @ 1..=64), Some(elapsed @ 0..=60_000)) = (parse(ticks), parse(elapsed)) else {
        diagnostic(stderr, "alpha mission tick count or elapsed limit rejected");
        return ExitCode::from(2);
    };
    let result = (|| -> Result<_, String> {
        let inputs = dayz_bootstrap::alpha_inputs::AlphaInputs::load_files(
            Path::new(bin),
            Path::new(scripts),
            Path::new(mission_path),
        )
        .map_err(|e| e.to_string())?;
        let input_receipt = serde_json::to_value(inputs.report()).map_err(|e| e.to_string())?;
        let mut mission =
            dayz_bootstrap::alpha_mission::AlphaMission::start(inputs, Path::new(world))
                .map_err(|e| e.to_string())?;
        let started = mission.snapshot();
        let mut last_tick = started.clone();
        for _ in 0..ticks {
            match mission.tick(elapsed) {
                Ok(snapshot) => last_tick = snapshot,
                Err(error) => {
                    let _ = mission.shutdown();
                    return Err(format!("mission tick failed: {error}"));
                }
            }
        }
        let stopped = mission.shutdown();
        Ok(serde_json::json!({
            "profile": "alpha-owned-mission-foundation-v1",
            "target_build": "1.30.164446.90",
            "requested_ticks": ticks,
            "elapsed_per_tick_ms": elapsed,
            "inputs": input_receipt,
            "started": started,
            "last_tick": last_tick,
            "shutdown": stopped,
            "server_ready": false,
            "scope": "finite Rust-owned source-bound lifecycle; world and client services incomplete"
        }))
    })();
    match result {
        Ok(report) => match write_report(stdout, &report) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                diagnostic(stderr, "alpha mission report output failed");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            diagnostic(stderr, &format!("alpha mission rejected: {error}"));
            ExitCode::from(1)
        }
    }
}

fn alpha_preflight(
    args: &[std::ffi::OsString],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ExitCode {
    let [bin, scripts, mission] = args else {
        diagnostic(
            stderr,
            "usage: dayz-bootstrap alpha-preflight <bin.pbo> <scripts.pbo> <mission-init.c>",
        );
        return ExitCode::from(2);
    };
    match dayz_bootstrap::alpha_inputs::AlphaInputs::load_files(
        Path::new(bin),
        Path::new(scripts),
        Path::new(mission),
    ) {
        Ok(inputs) => match write_report(stdout, inputs.report()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                diagnostic(stderr, "alpha input report output failed");
                ExitCode::from(1)
            }
        },
        Err(error) => {
            diagnostic(stderr, &format!("alpha input admission rejected: {error}"));
            ExitCode::from(1)
        }
    }
}

fn simulate_date(args: &[std::ffi::OsString]) -> ExitCode {
    if args.len() != 8 {
        diagnostic(
            &mut io::stderr().lock(),
            "usage: dayz-bootstrap simulate-date <bin.pbo> <scripts.pbo> <mission-init.c> <year> <month> <day> <hour> <minute>",
        );
        return ExitCode::from(2);
    }
    let date: Option<Vec<i32>> = args[3..]
        .iter()
        .map(|v| v.to_str().and_then(|s| s.parse().ok()))
        .collect();
    let Some(date) = date else {
        diagnostic(
            &mut io::stderr().lock(),
            "date must contain five signed 32-bit integers",
        );
        return ExitCode::from(2);
    };
    let result = (|| -> Result<_, String> {
        let load = |index: usize, limit: usize| -> Result<Vec<u8>, String> {
            let file = File::open(Path::new(&args[index])).map_err(|e| e.to_string())?;
            dayz_bootstrap::read_bounded(file, limit).map_err(|e| e.to_string())
        };
        let mut startup = dayz_bootstrap::admit(
            load(0, dayz_bootstrap::PACKAGE_LIMIT)?,
            load(1, dayz_bootstrap::PACKAGE_LIMIT)?,
            load(2, dayz_bootstrap::MISSION_LIMIT)?,
        )
        .map_err(|e| e.to_string())?;
        let initial = [date[0], date[1], date[2], date[3], date[4]];
        let mut world = DisposableWorld::new(initial);
        let attempt = startup
            .run_disposable_null_hive_once(
                &mut world,
                MissionPrepareLimits::default(),
                MissionLimits::default(),
            )
            .map_err(|e| format!("controlled main: {e:?}"))?;
        if attempt.report.status != MissionExecutionStatus::Completed || !attempt.report.committed {
            return Err(format!(
                "controlled main did not complete: {:?}",
                attempt.report.status
            ));
        }
        let boundary = startup
            .admit_disposable_factory_once(&world, FactoryLimits::default())
            .map_err(|e| format!("factory admission: {e:?}"))?;
        Ok(
            serde_json::json!({"profile":"disposable-null-hive-date-v1", "initial_date": initial, "result_date": world.date(), "date_applied": attempt.date_applied, "factory_boundary": format!("{boundary:?}"), "server_ready": false}),
        )
    })();
    match result {
        Ok(report) if write_report(&mut io::stdout().lock(), &report).is_ok() => ExitCode::SUCCESS,
        Ok(_) => {
            diagnostic(&mut io::stderr().lock(), "report output failed");
            ExitCode::from(1)
        }
        Err(e) => {
            diagnostic(
                &mut io::stderr().lock(),
                &format!("simulation rejected: {e}"),
            );
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailingWriter {
        bytes: Vec<u8>,
        allow: usize,
        fail_flush: bool,
    }
    impl Write for FailingWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if self.allow == 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
            }
            let n = data.len().min(self.allow);
            self.bytes.extend_from_slice(&data[..n]);
            self.allow -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.fail_flush {
                Err(io::Error::other("flush failure"))
            } else {
                Ok(())
            }
        }
    }
    fn writer(allow: usize, fail_flush: bool) -> FailingWriter {
        FailingWriter {
            bytes: Vec::new(),
            allow,
            fail_flush,
        }
    }

    #[test]
    fn output_write_and_flush_failures_are_errors_not_panics() {
        let report = serde_json::json!({"ok": true});
        let mut before = writer(0, false);
        assert!(write_report(&mut before, &report).is_err());
        assert!(before.bytes.is_empty());
        let mut partial = writer(3, false);
        assert!(write_report(&mut partial, &report).is_err());
        assert_eq!(partial.bytes.len(), 3);
        let mut flush = writer(100, true);
        assert!(write_report(&mut flush, &report).is_err());
        assert_eq!(flush.bytes, b"{\"ok\":true}\n");
        let mut good = writer(100, false);
        write_report(&mut good, &report).unwrap();
        assert_eq!(good.bytes, b"{\"ok\":true}\n");
    }

    #[test]
    fn stderr_failures_do_not_panic() {
        let mut broken = writer(0, false);
        diagnostic(&mut broken, "failure");
        let mut flush = writer(100, true);
        diagnostic(&mut flush, "failure");
    }

    #[test]
    fn c113_cli_bounds_precede_file_reads_and_output() {
        for (ticks, elapsed) in [
            ("0", "10"),
            ("65", "10"),
            ("1", "60001"),
            ("1", "-1"),
            ("x", "1"),
        ] {
            let args: Vec<_> = [
                "missing-bin",
                "missing-scripts",
                "missing-mission",
                "missing-world",
                ticks,
                elapsed,
            ]
            .into_iter()
            .map(std::ffi::OsString::from)
            .collect();
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            assert_eq!(
                alpha_mission(&args, &mut stdout, &mut stderr),
                ExitCode::from(2)
            );
            assert!(stdout.is_empty());
            assert!(stderr.starts_with(b"alpha mission tick count or elapsed limit rejected"));
        }
    }

    #[test]
    fn alpha_wrong_arity_never_emits_a_success_report() {
        for count in [0, 1, 2, 4] {
            let args = vec![std::ffi::OsString::from("unused"); count];
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            assert_eq!(
                alpha_preflight(&args, &mut stdout, &mut stderr),
                ExitCode::from(2)
            );
            assert!(stdout.is_empty());
            assert!(stderr.starts_with(b"usage: dayz-bootstrap alpha-preflight"));
        }
    }
    #[test]
    fn consumer_requires_success_and_complete_json() {
        fn accept(success: bool, bytes: &[u8]) -> bool {
            success
                && bytes.ends_with(b"\n")
                && serde_json::from_slice::<serde_json::Value>(bytes)
                    .is_ok_and(|v| v["profile"] == "pinned-offline-startup-input-preflight-v1")
        }
        assert!(accept(
            true,
            b"{\"profile\":\"pinned-offline-startup-input-preflight-v1\"}\n"
        ));
        assert!(!accept(
            false,
            b"{\"profile\":\"pinned-offline-startup-input-preflight-v1\"}\n"
        ));
        assert!(!accept(true, b"{\"profile\":"));
        assert!(!accept(false, b"{\"profile\":"));
    }

    #[test]
    fn lifecycle_cli_rejects_bounds_before_opening_inputs() {
        for args in [
            vec![],
            vec!["a", "b", "c", "d", "0", "1"],
            vec!["a", "b", "c", "d", "65", "1"],
            vec!["a", "b", "c", "d", "1", "60001"],
        ] {
            let args: Vec<_> = args.into_iter().map(std::ffi::OsString::from).collect();
            let mut out = Vec::new();
            let mut err = Vec::new();
            assert_eq!(
                alpha_lifecycle(&args, &mut out, &mut err),
                ExitCode::from(2)
            );
            assert!(out.is_empty() && !err.is_empty());
        }
    }
}
