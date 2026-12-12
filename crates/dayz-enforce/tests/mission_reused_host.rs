//! Controlled Rust regression across successive runs, not native rollback proof.
use dayz_enforce::mission_entry::*;
use dayz_pbo::SharedPinnedPackage;
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read};

fn source() -> MissionMainSource {
    fn read(variable: &str, maximum: u64) -> Vec<u8> {
        let file = File::open(std::env::var_os(variable).expect("explicit pinned fixture path"))
            .expect("read-only fixture file");
        let mut bytes = Vec::new();
        file.take(maximum + 1).read_to_end(&mut bytes).unwrap();
        assert!(bytes.len() as u64 <= maximum, "fixture admission bound");
        bytes
    }
    let mission = read("DAYZ_C22_MISSION_INIT", 65536);
    let package = read("DAYZ_C22_SCRIPTS_PBO", 16 * 1024 * 1024);
    assert_eq!(
        format!("{:x}", Sha256::digest(&mission)),
        "73658fca45ade1c54d7ee729b31f78f3c27b46282ffd3d503d10b524b8a20afb"
    );
    assert_eq!(
        format!("{:x}", Sha256::digest(&package)),
        "ff0ad7ee5297c75da74364569a830bc0223315c0131579a0c11a7875d64cb2e2"
    );
    let digest: [u8; 32] = Sha256::digest(&package).into();
    let shared = SharedPinnedPackage::from_bytes(package, &[digest]).unwrap();
    MissionMainSource::from_shared(mission, shared).unwrap()
}

#[test]
#[ignore = "requires the exact private original mission and Scripts via DAYZ_C22_* paths"]
fn failed_second_run_preserves_prior_commit_and_does_not_leak_to_third_run() {
    let source = source();
    let program = prepare_mission_main(&source, MissionPrepareLimits::default()).unwrap();
    let date = MissionDate {
        year: 2026,
        month: 9,
        day: 20,
        hour: 12,
        minute: 34,
    };
    let mut host = ControlledMissionHost::new(date, true);

    let first = execute_mission_main(&program, &mut host, MissionLimits::default());
    assert_eq!(first.status, MissionExecutionStatus::Completed);
    assert!(first.committed);
    assert_eq!(host.snapshot().date, date);
    assert_eq!(host.snapshot().init_offline_count, 1);
    let committed = host.snapshot();

    host = host.with_fault_before(Some(MissionHostOperation::GetDate));
    let failed = execute_mission_main(&program, &mut host, MissionLimits::default());
    assert_eq!(failed.status, MissionExecutionStatus::Failed);
    assert!(!failed.committed);
    assert_eq!(failed.return_value, None);
    let error = failed.error.as_ref().unwrap();
    assert_eq!(error.kind, MissionExecutionErrorKind::HostFailure);
    assert_eq!(error.operation, Some(MissionHostOperation::GetDate));
    assert_eq!(host.snapshot(), committed);
    assert_eq!(failed.caller, committed);
    assert_eq!(
        failed.working.init_offline_count,
        committed.init_offline_count + 1
    );
    assert_eq!(failed.working.date, committed.date);
    assert!(!failed.trace.iter().any(|event| matches!(
        event,
        MissionTraceEvent::LocalWrite {
            kind: MissionWriteKind::Out,
            ..
        }
    )));

    host = host.with_fault_before(None);
    let third = execute_mission_main(&program, &mut host, MissionLimits::default());
    assert_eq!(third.status, MissionExecutionStatus::Completed);
    assert!(third.committed);
    assert_eq!(host.snapshot().date, committed.date);
    assert_eq!(host.snapshot().init_offline_count, 2);
}
