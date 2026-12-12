use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
fn audit(path: &Path, member: &str, query: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_dayz-audit"))
        .arg(path)
        .args([member, "--declared-query", query])
        .output()
        .unwrap()
}
#[test]
fn declared_query_rejects_arguments_and_unpinned_source() {
    let missing = Command::new(env!("CARGO_BIN_EXE_dayz-audit"))
        .args(["not-used", "config.bin", "--declared-query"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("usage:"));
    let dir = std::env::temp_dir().join(format!("dayz-config-cli-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("unpinned.pbo");
    fs::write(&path, b"not the pinned package").unwrap();
    let wrong = audit(&path, "EnScript.c", "CfgSlots");
    assert_eq!(wrong.status.code(), Some(1));
    assert!(wrong.stdout.is_empty());
    let rejected = audit(&path, "config.bin", "CfgSlots");
    assert_eq!(rejected.status.code(), Some(2));
    let j: Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(j["schema"], "dayz-audit.declared-config.v1");
    assert_eq!(j["status"], "RejectedSource");
    assert_eq!(j["error"]["kind"], "PackageIdentity");
    assert_eq!(j["native_reference_verified"], false);
    fs::remove_file(&path).unwrap();
    fs::remove_dir(&dir).unwrap();
}
#[test]
#[ignore = "requires private exact DAYZ_C18_BIN_PBO and DAYZ_C18_SCRIPTS_PBO"]
fn declared_query_reads_original_config_with_explicit_scope_and_raw_types() {
    let bin = std::env::var_os("DAYZ_C18_BIN_PBO").expect("DAYZ_C18_BIN_PBO");
    let scripts = std::env::var_os("DAYZ_C18_SCRIPTS_PBO").expect("DAYZ_C18_SCRIPTS_PBO");
    let output = audit(
        Path::new(&bin),
        "config.bin",
        "CfgAddons.PreloadAddons.DayZ.list",
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let j: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(j["value"]["kind"], "StringArray");
    assert_eq!(j["value"]["items"][0]["utf8"], "DZ_Data");
    assert_eq!(j["value"]["items"][1]["utf8"], "DZ_Scripts");
    assert_eq!(j["location"]["record_span"], json!([76588, 76616]));
    assert_eq!(j["whole_file_validated"], false);
    assert_eq!(j["native_reference_verified"], false);
    let output = audit(
        Path::new(&scripts),
        "config.bin",
        "CfgPatches.DZ_Scripts.requiredVersion",
    );
    assert!(output.status.success());
    let j: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(j["value"]["kind"], "F32Bits");
    assert_eq!(j["value"]["hex"], "0x3dcccccd");
    let output = audit(Path::new(&scripts), "config.bin", "CfgSlots.Slot_Head.show");
    assert!(output.status.success());
    let j: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(j["value"]["kind"], "StringBytes");
    assert_eq!(j["value"]["utf8"], "false");
    assert_eq!(j["source"]["member_index"], 3048);
    assert_eq!(
        j["location"]["package_record_span"],
        json!([14142617, 14142630])
    );
    let output = audit(
        Path::new(&scripts),
        "config.bin",
        "CfgPatches.DOES_NOT_EXIST",
    );
    assert_eq!(output.status.code(), Some(2));
    let j: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(j["status"], "RejectedQuery");
    assert_eq!(j["error"]["kind"], "NotFoundDeclared");
}
