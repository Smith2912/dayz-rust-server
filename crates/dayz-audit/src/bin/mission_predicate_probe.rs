//! Execute pinned source-class predicates without constructing a native mission.
use dayz_enforce::mission_entry::{MissionExecutionStatus, MissionMainSource, predicates::*};
use dayz_pbo::SharedPinnedPackage;
use serde_json::json;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    process::ExitCode,
};

const SCRIPTS: [u8; 32] = [
    255, 10, 215, 238, 82, 151, 199, 93, 167, 67, 100, 86, 154, 131, 11, 192, 34, 51, 21, 192, 19,
    21, 121, 160, 193, 26, 120, 117, 214, 76, 178, 226,
];
type Failure = (u8, String);
fn reject(error: impl std::fmt::Display) -> Failure {
    (2, error.to_string())
}
fn read(path: &OsStr, maximum: u64) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(maximum + 1).read_to_end(&mut bytes))
        .map_err(|error| (1, format!("source read: {error}")))?;
    if bytes.len() as u64 > maximum {
        return Err((1, format!("source intake exceeds {maximum} bytes")));
    }
    Ok(bytes)
}
fn run() -> Result<bool, Failure> {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        (
            1,
            "usage: dayz-mission-predicate-probe <scripts.pbo> <original-init.c>".to_owned(),
        )
    };
    let package_path = args
        .next()
        .filter(|path| path != "--help")
        .ok_or_else(usage)?;
    let mission_path = args.next().ok_or_else(usage)?;
    if args.next().is_some() {
        return Err(usage());
    }
    let package_bytes = read(&package_path, 16 * 1024 * 1024)?;
    let mission_bytes = read(&mission_path, 65536)?;
    let mission_capacity = mission_bytes.capacity();
    let shared = SharedPinnedPackage::from_bytes(package_bytes, &[SCRIPTS]).map_err(reject)?;
    let source = MissionMainSource::from_shared(mission_bytes, shared.clone()).map_err(reject)?;
    let shared_owner = source.shared_package().shares_storage_with(&shared);
    let source_storage = json!({
        "scripts_payload_bytes":shared.package().bytes_len(),
        "scripts_retained_capacity_bytes":shared.input_capacity(),
        "mission_bytes":source.identity().mission_bytes,
        "mission_capacity_observed_at_intake_bytes":mission_capacity,
        "source_memory_excluded_from_execution_budget":true,
        "io_json_allocator_rss_unmeasured":true
    });
    drop(shared);
    let program =
        prepare_mission_predicates(&source, PredicatePrepareLimits::default()).map_err(reject)?;
    let mut reports = Vec::new();
    reports.try_reserve_exact(10).map_err(reject)?;
    for class in [
        MissionClass::Mission,
        MissionClass::MissionBaseWorld,
        MissionClass::MissionBase,
        MissionClass::MissionServer,
        MissionClass::CustomMission,
    ] {
        for predicate in [MissionPredicate::IsServer, MissionPredicate::IsPaused] {
            let binding =
                bind_mission_predicate(&program, class, predicate, PredicateLimits::default())
                    .map_err(reject)?;
            reports.push(execute_mission_predicate(
                &binding,
                PredicateLimits::default(),
            ));
        }
    }
    let completed = shared_owner
        && reports.len() == 10
        && reports.iter().all(|report| {
            report.status == MissionExecutionStatus::Completed && report.error.is_none()
        });
    let output = json!({
        "schema":"dayz-mission-predicate-probe.v1",
        "all_queries_completed":completed,
        "scope":"pinned source-class selectors and shared pure Boolean evaluator",
        "native_mission_constructed":false,"native_reference_verified":false,
        "world_client_verified":false,"playable_server_verified":false,"game_listener_opened":false,
        "source_identity":source.identity(),"source_storage":source_storage,
        "intake":{"scripts_file_reads":1,"mission_file_reads":1,
            "shared_owner_retained":shared_owner,"root_shared_handle_dropped_before_execution":true},
        "program":{"members":program.members(),"classes":program.classes(),"methods":program.methods(),
            "source_nodes":program.node_count(),"edges":program.edge_count(),
            "depth":program.max_depth(),"charged_preparation_bytes":program.charged_bytes()},
        "prepare_limits":PredicatePrepareLimits::default(),"execution_limits":PredicateLimits::default(),
        "reports":reports
    });
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &output).map_err(|error| (1, error.to_string()))?;
    stdout
        .write_all(b"\n")
        .and_then(|_| stdout.flush())
        .map_err(|error| (1, error.to_string()))?;
    Ok(completed)
}
fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err((code, error)) => {
            eprintln!("dayz-mission-predicate-probe: {error}");
            ExitCode::from(code)
        }
    }
}
