//! End-to-end offline CLI checks using unsigned synthetic archives only.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

static CASE: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Fixture {
    fn new(entries: &[(&str, &[u8])]) -> Self {
        let mut bytes = Vec::new();
        for &(name, payload) in entries {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
            for n in [0u32, 0, 0, 0, payload.len() as u32] {
                bytes.extend(n.to_le_bytes());
            }
        }
        bytes.extend([0; 21]);
        for &(_, payload) in entries {
            bytes.extend_from_slice(payload);
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/audit-cli-tests");
        fs::create_dir_all(&root).unwrap();
        let directory = root.join(format!(
            "{}-{}",
            std::process::id(),
            CASE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap(); // Never replace another fixture.
        let path = directory.join("fixture with spaces.pbo");
        fs::write(&path, &bytes).unwrap();
        Self { path, bytes }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dayz-audit"))
            .arg(&self.path)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Exact owned file and empty directory only; no recursive cleanup.
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}

fn report(output: &Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{:?}", output);
    assert!(output.stderr.is_empty(), "{:?}", output);
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn preserves_inventory_and_raw_member_and_reports_actual_source_ranges() {
    let source = b"const int N = 1;\nclass C { int field; void M() {} }\n";
    let fixture = Fixture::new(&[("other.bin", b"other"), ("Scripts\\Test.c", source)]);
    let inventory = report(&fixture.run(&[]), 0);
    assert_eq!(inventory["entry_count"], 2);
    assert_eq!(
        inventory["sha256"],
        format!("{:x}", Sha256::digest(&fixture.bytes))
    );
    let raw = fixture.run(&["scripts/TEST.C"]);
    assert_eq!(raw.status.code(), Some(0));
    assert_eq!(raw.stdout, source);
    assert!(raw.stderr.is_empty());

    for profile in ["strict", "signatures"] {
        let r = report(
            &fixture.run(&["scripts/TEST.C", "--declarations", profile]),
            0,
        );
        assert_eq!(r["schema"], "dayz-audit.declarations.v1");
        assert_eq!(r["status"], "ParsedSurface");
        assert_eq!(r["is_success"], true);
        assert_eq!(r["member_index"], 1);
        assert_eq!(r["member_name"], "Scripts\\Test.c");
        assert_eq!(r["member_bytes"], source.len());
        assert_eq!(r["package_bytes"], fixture.bytes.len());
        assert_eq!(r["member_sha256"], format!("{:x}", Sha256::digest(source)));
        assert_eq!(r["package_sha256"], inventory["sha256"]);
        assert_eq!(
            r["source_path"],
            fixture.path.canonicalize().unwrap().display().to_string()
        );
        assert!(
            r["package_sha256_origin"]
                .as_str()
                .unwrap()
                .contains("not authentication")
        );
        assert!(
            r["range_convention"]
                .as_str()
                .unwrap()
                .contains("end exclusive")
        );
        assert_eq!(r["declarations"].as_array().unwrap().len(), 2);
        assert_eq!(r["declarations"][0]["name"], "N");
        assert_eq!(r["declarations"][0]["kind"], "constant");
        assert_eq!(
            r["declarations"][0]["span"],
            serde_json::json!({"start":0,"end":16})
        );
        let class = &r["declarations"][1];
        assert_eq!(class["name"], "C");
        assert_eq!(class["span"], serde_json::json!({"start":17,"end":51}));
        assert_eq!(
            class["members"][0],
            serde_json::json!({
                "kind":"field", "name":"field", "span":{"start":27,"end":37}
            })
        );
        assert_eq!(
            class["members"][1],
            serde_json::json!({
                "kind":"method", "name":"M", "span":{"start":38,"end":49}
            })
        );
        assert!(r["diagnostics"].as_array().unwrap().is_empty());
    }
    assert_eq!(fs::read(&fixture.path).unwrap(), fixture.bytes);
}

#[test]
fn explicit_profile_has_no_fallback_and_failures_have_no_partial_tree() {
    let source = b"class A {}; typedef int[] TypeID; proto void Ping(out int value);";
    let fixture = Fixture::new(&[("sample.c", source)]);
    let strict = report(&fixture.run(&["sample.c", "--declarations", "strict"]), 2);
    assert_eq!(strict["profile"], "StrictC2");
    assert_eq!(strict["status"], "UnsupportedSyntax");
    assert_eq!(strict["is_success"], false);
    assert!(strict["declarations"].as_array().unwrap().is_empty());
    assert!(!strict["diagnostics"].as_array().unwrap().is_empty());
    let extended = report(
        &fixture.run(&["sample.c", "--declarations", "signatures"]),
        0,
    );
    assert_eq!(extended["profile"], "SignatureSurfaceV1");
    let items = extended["declarations"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["members"], serde_json::json!([]));
    assert_eq!(items[1]["kind"], "alias");
    assert_eq!(items[1]["name"], "TypeID");
    assert_eq!(items[2]["kind"], "function");
    assert_eq!(items[2]["name"], "Ping");
}

#[test]
fn directive_and_lexical_results_are_explicit_even_after_valid_prefixes() {
    for (source, status) in [
        (
            &b"class A {};\n#ifdef UNKNOWN\n#endif\n"[..],
            "NeedsPreprocessing",
        ),
        (&b"class A {};\n#ifdef UNKNOWN\n\""[..], "LexicalError"),
    ] {
        let fixture = Fixture::new(&[("sample.c", source)]);
        for profile in ["strict", "signatures"] {
            let r = report(&fixture.run(&["sample.c", "--declarations", profile]), 2);
            assert_eq!(r["status"], status);
            assert_eq!(r["is_success"], false);
            assert!(r["declarations"].as_array().unwrap().is_empty());
            let span = &r["diagnostics"][0]["span"];
            assert!(span["start"].as_u64().unwrap() <= span["end"].as_u64().unwrap());
            assert!(span["end"].as_u64().unwrap() <= source.len() as u64);
        }
    }
}

#[test]
fn default_member_byte_limit_remains_an_analysis_failure() {
    let source = vec![b' '; 1_048_577];
    let fixture = Fixture::new(&[("large.c", &source)]);
    let r = report(
        &fixture.run(&["large.c", "--declarations", "signatures"]),
        2,
    );
    assert_eq!(r["status"], "LimitExceeded");
    assert_eq!(r["diagnostics"][0]["reason_debug"], "Limit(Bytes)");
    assert!(r["declarations"].as_array().unwrap().is_empty());
}

#[test]
fn bad_arguments_missing_members_and_corrupt_packages_are_operational_errors() {
    let fixture = Fixture::new(&[("sample.c", b"class A {}")]);
    for args in [
        vec!["sample.c", "--declarations"],
        vec!["sample.c", "--declarations", "unknown"],
        vec!["sample.c", "--unknown", "strict"],
        vec!["sample.c", "--declarations", "strict", "extra"],
        vec!["missing.c", "--declarations", "strict"],
    ] {
        let output = fixture.run(&args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    fs::write(&fixture.path, b"not a package").unwrap();
    let output = fixture.run(&["sample.c", "--declarations", "strict"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}
