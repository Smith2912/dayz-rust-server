use dayz_bootstrap::{
    MISSION_LIMIT, PACKAGE_LIMIT, Stage, preflight, preflight_files, read_bounded,
};
use std::{
    io::{self, Read},
    path::PathBuf,
};

#[test]
fn simulate_date_rejects_invalid_inputs_without_success_output() {
    use std::process::Command;
    let exe = env!("CARGO_BIN_EXE_dayz-bootstrap");
    for args in [
        vec!["simulate-date"],
        vec!["simulate-date", "x", "x", "x", "x", "9", "20", "0", "0"],
        vec!["simulate-date", "x", "x", "x", "2025", "9", "20", "0", "0"],
    ] {
        let out = Command::new(exe).args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
}

#[test]
#[ignore = "requires explicitly supplied pinned reference files"]
fn legacy_relative_bin_named_simulate_date_remains_a_path() {
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.0.join("simulate-date"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let seq = NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed);
    let scratch = std::env::temp_dir().join(format!(
        "dayz-bootstrap-legacy-{}-{}-{seq}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&scratch).unwrap();
    let scratch = Scratch(scratch);
    let target = scratch.0.join("simulate-date");
    if std::fs::hard_link(root.join("dta/bin.pbo"), &target).is_err() {
        std::fs::copy(root.join("dta/bin.pbo"), &target).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_dayz-bootstrap"))
        .current_dir(&scratch.0)
        .arg("simulate-date")
        .arg(root.join("dta/scripts.pbo"))
        .arg(root.join("mpmissions/dayzOffline.chernarusplus/init.c"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        report["profile"],
        "pinned-offline-startup-input-preflight-v1"
    );
}

#[test]
#[ignore = "requires explicitly supplied pinned reference files"]
fn simulate_date_runs_pinned_source_and_reports_unsupported_factory() {
    use std::process::Command;
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let out = Command::new(env!("CARGO_BIN_EXE_dayz-bootstrap"))
        .arg("simulate-date")
        .arg(root.join("dta/bin.pbo"))
        .arg(root.join("dta/scripts.pbo"))
        .arg(root.join("mpmissions/dayzOffline.chernarusplus/init.c"))
        .args(["2025", "1", "12", "8", "30"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["profile"], "disposable-null-hive-date-v1");
    assert_eq!(
        result["result_date"],
        serde_json::json!([2025, 9, 20, 8, 30])
    );
    assert_eq!(result["date_applied"], true);
    assert_eq!(result["factory_boundary"], "UnsupportedConstruction");
    assert_eq!(result["server_ready"], false);
}

#[test]
fn bounded_reader_handles_exact_excess_and_fragmentation() {
    struct Fragments<'a>(&'a [u8]);
    impl Read for Fragments<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(out.len()).min(1);
            out[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }
    assert_eq!(read_bounded(Fragments(b"abc"), 3).unwrap(), b"abc");
    assert_eq!(
        read_bounded(Fragments(b"abcd"), 3).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(read_bounded(Fragments(b""), 0).unwrap().is_empty());
}

#[test]
fn admission_fails_closed_before_report() {
    assert_eq!(
        preflight(vec![], vec![], vec![]).unwrap_err().stage,
        Stage::MissionSource
    );
    assert_eq!(
        preflight(vec![1], vec![1], vec![1]).unwrap_err().stage,
        Stage::BinPackage
    );
    assert_eq!(
        preflight_files(
            &PathBuf::from("missing-c45-input"),
            &PathBuf::new(),
            &PathBuf::new()
        )
        .unwrap_err()
        .stage,
        Stage::ReadBin
    );
    assert!(
        read_bounded(
            io::repeat(0).take((PACKAGE_LIMIT + 1) as u64),
            PACKAGE_LIMIT
        )
        .is_err()
    );
    assert!(
        read_bounded(
            io::repeat(0).take((MISSION_LIMIT + 1) as u64),
            MISSION_LIMIT
        )
        .is_err()
    );
}

#[test]
#[ignore = "requires explicitly supplied pinned reference files; run separately"]
fn retained_reference_admission_and_corruption() {
    let root = PathBuf::from(std::env::var_os("DAYZ_C45_REFERENCE").expect("reference root"));
    let bin = std::fs::read(root.join("dta/bin.pbo")).unwrap();
    let scripts = std::fs::read(root.join("dta/scripts.pbo")).unwrap();
    let mission = std::fs::read(root.join("mpmissions/dayzOffline.chernarusplus/init.c")).unwrap();
    let report = preflight(bin.clone(), scripts.clone(), mission.clone()).unwrap();
    assert!(report.scripts_shared_owner);
    assert_eq!(
        report.declarations[1].path,
        "CfgPatches.DZ_Scripts.requiredAddons"
    );
    assert!(report.declarations[1].values.is_empty());
    assert_eq!(report.mission_prepared_nodes, 84);
    assert_eq!(report.unsupported_stages.len(), 7);
    let mut broken_bin = bin.clone();
    broken_bin[0] ^= 1;
    assert_eq!(
        preflight(broken_bin, scripts.clone(), mission.clone())
            .unwrap_err()
            .stage,
        Stage::BinPackage
    );
    let mut broken_scripts = scripts.clone();
    broken_scripts[0] ^= 1;
    assert_eq!(
        preflight(bin.clone(), broken_scripts, mission.clone())
            .unwrap_err()
            .stage,
        Stage::ScriptsPackage
    );
    let mut broken_mission = mission.clone();
    broken_mission[0] ^= 1;
    assert_eq!(
        preflight(bin, scripts, broken_mission).unwrap_err().stage,
        Stage::MissionSource
    );
}

#[test]
fn cli_failures_never_publish_success() {
    use std::process::Command;
    let exe = env!("CARGO_BIN_EXE_dayz-bootstrap");
    let empty = Command::new(exe).output().unwrap();
    assert!(!empty.status.success());
    assert!(empty.stdout.is_empty());
    let missing = Command::new(exe)
        .args(["missing-c45-input", "missing", "missing"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(missing.stdout.is_empty());
}
