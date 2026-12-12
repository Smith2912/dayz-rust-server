//! Offline executable integration oracles; no game, VM or socket operations.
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
    fn new(source: &[u8]) -> Self {
        let mut bytes = Vec::new();
        for (name, payload) in [
            ("decoy.bin", b"decoy".as_slice()),
            ("Scripts\\Body.c", source),
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
            for value in [0_u32, 0, 0, 0, payload.len() as u32] {
                bytes.extend(value.to_le_bytes());
            }
        }
        bytes.extend([0; 21]);
        bytes.extend(b"decoy");
        bytes.extend(source);
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/audit-body-cli-tests");
        fs::create_dir_all(&root).unwrap();
        let directory = root.join(format!(
            "{}-{}",
            std::process::id(),
            CASE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("body fixture.pbo");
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

    fn body(&self, index: &str) -> Output {
        self.run(&["scripts/BODY.C", "--body", index])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Exact owned file and empty directory only; preserve any unexpected file.
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().unwrap());
    }
}

fn report(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn no_tree(value: &Value, status: &str) {
    assert_eq!(value["status"], status);
    assert_eq!(value["is_success"], false);
    assert!(value["body"].is_null());
    assert_eq!(value["node_count"], 0);
    assert_eq!(value["max_depth"], 0);
    assert!(value["diagnostics"].as_array().unwrap().len() <= 1);
}

#[test]
fn actual_member_binding_nested_ast_and_zero_based_definition_selection() {
    let source = b"proto native void P(); void F(){return Outer(Inner(arg), other);}";
    let fixture = Fixture::new(source);
    let value = report(fixture.body("0"), 0);
    assert_eq!(value["schema"], "dayz-audit.body.v1");
    assert_eq!(value["profile"], "BodySurfaceV1");
    assert_eq!(value["declaration_profile"], "SignatureSurfaceV1");
    assert_eq!(value["source_status"], "ParsedSurface");
    assert_eq!(value["status"], "ParsedBody");
    assert_eq!(value["is_success"], true);
    assert_eq!(value["definition_index"], 0);
    assert_eq!(value["member_index"], 1);
    assert_eq!(value["member_name"], "Scripts\\Body.c");
    assert_eq!(value["member_bytes"], source.len());
    assert_eq!(value["package_bytes"], fixture.bytes.len());
    assert_eq!(
        value["package_sha256"],
        format!("{:x}", Sha256::digest(&fixture.bytes))
    );
    assert_eq!(
        value["member_sha256"],
        format!("{:x}", Sha256::digest(source))
    );
    assert_eq!(
        value["source_path"],
        fixture.path.canonicalize().unwrap().display().to_string()
    );
    assert_eq!(
        value["body_span"],
        serde_json::json!({"start":31,"end":source.len()})
    );
    assert_eq!(value["node_count"], 6);
    assert_eq!(value["max_depth"], 5);
    let statement = &value["body"]["statements"][0];
    assert_eq!(value["body"]["kind"], "Block");
    assert_eq!(statement["kind"], "Return");
    assert_eq!(
        statement["keyword"],
        serde_json::json!({"start":32,"end":38})
    );
    assert_eq!(statement["value"]["callee"]["text"], "Outer");
    assert_eq!(statement["value"]["args"][0]["callee"]["text"], "Inner");
    assert_eq!(statement["value"]["args"][0]["args"][0]["text"], "arg");
    assert_eq!(statement["value"]["args"][1]["text"], "other");
    assert!(value["diagnostics"].as_array().unwrap().is_empty());
}

#[test]
fn unsupported_and_malformed_bodies_are_json_failures_without_partial_trees() {
    for (source, expected) in [
        (
            b"void F(){return object.Value();}".as_slice(),
            "UnsupportedBodySyntax",
        ),
        (b"void F(){return value}".as_slice(), "MalformedBody"),
        (b"void F(){return;}".as_slice(), "MalformedBody"),
        (b"void F(){if(value);}".as_slice(), "UnsupportedBodySyntax"),
    ] {
        let fixture = Fixture::new(source);
        let value = report(fixture.body("0"), 2);
        assert_eq!(value["source_status"], "ParsedSurface");
        no_tree(&value, expected);
        assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn prototype_out_of_range_and_preprocessing_never_fabricate_a_body() {
    for (source, index, source_status) in [
        (b"proto native void F();".as_slice(), "0", "ParsedSurface"),
        (b"void F(){}".as_slice(), "99", "ParsedSurface"),
        (
            b"#ifdef ENABLE\nvoid F(){}\n#endif\n".as_slice(),
            "0",
            "NeedsPreprocessing",
        ),
    ] {
        let value = report(Fixture::new(source).body(index), 2);
        no_tree(&value, "InvalidSelection");
        assert_eq!(value["source_status"], source_status);
        assert!(value["body_span"].is_null());
    }
}

#[test]
fn bad_index_and_flags_are_operational_errors_while_legacy_modes_remain() {
    let source = b"const int N=1; class C { void F(){} }";
    let fixture = Fixture::new(source);
    for args in [
        vec!["scripts/BODY.C", "--body"],
        vec!["scripts/BODY.C", "--body", "-1"],
        vec!["scripts/BODY.C", "--body", "nope"],
        vec!["scripts/BODY.C", "--body", "184467440737095516160"],
        vec!["scripts/BODY.C", "--body", "0", "extra"],
        vec!["scripts/BODY.C", "--unknown", "0"],
    ] {
        let output = fixture.run(&args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    let inventory = report(fixture.run(&[]), 0);
    assert_eq!(inventory["entry_count"], 2);
    let raw = fixture.run(&["scripts/BODY.C"]);
    assert!(raw.status.success());
    assert_eq!(raw.stdout, source);
    for profile in ["strict", "signatures"] {
        let value = report(
            fixture.run(&["scripts/BODY.C", "--declarations", profile]),
            0,
        );
        assert_eq!(value["schema"], "dayz-audit.declarations.v1");
        assert_eq!(value["status"], "ParsedSurface");
    }
}

#[test]
fn cli_depth_budget_is_reported_and_rejects_before_ast_projection() {
    let source = format!(
        "void F(){{return {}name{};}}",
        "F(".repeat(64),
        ")".repeat(64)
    );
    let value = report(Fixture::new(source.as_bytes()).body("0"), 2);
    assert_eq!(value["source_status"], "ParsedSurface");
    assert_eq!(value["limits"]["max_depth"], 64);
    assert_eq!(value["limits"]["max_nodes"], 4096);
    assert_eq!(value["limits"]["max_diagnostics"], 1);
    no_tree(&value, "ResourceLimit");
}
