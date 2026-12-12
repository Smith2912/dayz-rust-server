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
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/audit-guarded-body-cli-tests");
        fs::create_dir_all(&root).unwrap();
        let directory = root.join(format!(
            "{}-{}",
            std::process::id(),
            CASE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("guarded fixture.pbo");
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
        self.run(&["scripts/BODY.C", "--guarded-body", index])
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
fn guarded_ast_binds_actual_member_and_preserves_all_source_ranges() {
    // Offsets are authored from this literal, including the 23-byte prototype.
    let source =
        b"proto native void P(); void F(){int n=Find(item);if(n>=0){Remove(n);}return true;}";
    let fixture = Fixture::new(source);
    let value = report(fixture.body("0"), 0);
    assert_eq!(value["schema"], "dayz-audit.guarded-body.v1");
    assert_eq!(value["profile"], "GuardedBodyV1");
    assert_eq!(value["declaration_profile"], "SignatureSurfaceV1");
    assert_eq!(value["source_status"], "ParsedSurface");
    assert_eq!(value["status"], "ParsedBody");
    assert_eq!(value["member_index"], 1);
    assert_eq!(value["member_name"], "Scripts\\Body.c");
    assert_eq!(value["definition_index"], 0);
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
    assert_eq!(value["body_span"], serde_json::json!({"start":31,"end":82}));
    assert_eq!(value["node_count"], 14);
    assert_eq!(value["max_depth"], 6);
    assert!(value["diagnostics"].as_array().unwrap().is_empty());
    let statements = value["body"]["statements"].as_array().unwrap();
    assert_eq!(statements.len(), 3);
    assert_eq!(statements[0]["kind"], "Local");
    assert_eq!(statements[0]["type_name"]["text"], "int");
    assert_eq!(statements[0]["name"]["text"], "n");
    assert_eq!(statements[0]["value"]["callee"]["text"], "Find");
    assert_eq!(statements[0]["value"]["args"][0]["text"], "item");
    let guarded = &statements[1];
    assert_eq!(guarded["kind"], "If");
    assert_eq!(guarded["span"], serde_json::json!({"start":49,"end":69}));
    assert_eq!(guarded["keyword"], serde_json::json!({"start":49,"end":51}));
    assert_eq!(guarded["open"], serde_json::json!({"start":51,"end":52}));
    assert_eq!(guarded["close"], serde_json::json!({"start":56,"end":57}));
    assert_eq!(guarded["condition"]["kind"], "CompareGe");
    assert_eq!(
        guarded["condition"]["operator"],
        serde_json::json!({"start":53,"end":55})
    );
    assert_eq!(guarded["condition"]["left"]["text"], "n");
    assert_eq!(guarded["condition"]["right"]["kind"], "Decimal");
    assert_eq!(guarded["condition"]["right"]["text"], "0");
    assert_eq!(
        guarded["then_block"]["span"],
        serde_json::json!({"start":57,"end":69})
    );
    assert_eq!(
        guarded["then_block"]["statements"][0]["call"]["callee"]["text"],
        "Remove"
    );
    assert_eq!(statements[2]["kind"], "Return");
    assert_eq!(statements[2]["value"]["kind"], "Boolean");
    assert_eq!(statements[2]["value"]["text"], "true");
    assert_eq!(
        statements[2]["value"]["span"],
        serde_json::json!({"start":76,"end":80})
    );
    // Explicit new mode does not widen the existing body profile.
    let old = report(fixture.run(&["scripts/BODY.C", "--body", "0"]), 2);
    assert_eq!(old["profile"], "BodySurfaceV1");
    assert_eq!(old["schema"], "dayz-audit.body.v1");
    no_tree(&old, "UnsupportedBodySyntax");
}

#[test]
fn nested_if_and_comparison_left_subtrees_keep_order_and_depth() {
    let nested = Fixture::new(b"void F(){if(true){if(false){return 42;}}return false;}");
    let value = report(nested.body("0"), 0);
    assert_eq!(value["node_count"], 11);
    assert_eq!(value["max_depth"], 7);
    let outer = &value["body"]["statements"][0];
    assert_eq!(outer["condition"]["text"], "true");
    let inner = &outer["then_block"]["statements"][0];
    assert_eq!(inner["condition"]["text"], "false");
    assert_eq!(
        inner["then_block"]["statements"][0]["value"]["kind"],
        "Decimal"
    );
    assert_eq!(inner["then_block"]["statements"][0]["value"]["text"], "42");
    assert_eq!(value["body"]["statements"][1]["value"]["text"], "false");
    let comparison = Fixture::new(b"void F(){return Outer(Inner(x))>=Right(y>=0);}");
    let value = report(comparison.body("0"), 0);
    assert_eq!(value["node_count"], 10);
    assert_eq!(value["max_depth"], 6);
    let compare = &value["body"]["statements"][0]["value"];
    assert_eq!(compare["kind"], "CompareGe");
    assert_eq!(compare["left"]["callee"]["text"], "Outer");
    assert_eq!(compare["left"]["args"][0]["callee"]["text"], "Inner");
    assert_eq!(compare["left"]["args"][0]["args"][0]["text"], "x");
    assert_eq!(compare["right"]["callee"]["text"], "Right");
    assert_eq!(compare["right"]["args"][0]["kind"], "CompareGe");
    assert_eq!(compare["right"]["args"][0]["left"]["text"], "y");
    assert_eq!(compare["right"]["args"][0]["right"]["text"], "0");
}

#[test]
fn rejected_conditionals_never_publish_a_prefix_tree() {
    for (source, expected) in [
        ("void F(){if(){return true;}}", "MalformedBody"),
        ("void F(){if(true) return false;}", "MalformedBody"),
        ("void F(){return value>=;}", "MalformedBody"),
        ("void F(){F();return;}", "MalformedBody"),
        ("void F(){return true false;}", "MalformedBody"),
        ("void F(){F(value 0);}", "MalformedBody"),
        ("void F(){if(true){}else{}}", "UnsupportedBodySyntax"),
        ("void F(){return a>=b>=c;}", "UnsupportedBodySyntax"),
        ("void F(){return a > = b;}", "UnsupportedBodySyntax"),
        ("void F(){return a >/*gap*/= b;}", "UnsupportedBodySyntax"),
        ("void F(){return (true);}", "UnsupportedBodySyntax"),
        ("void F(){return 1.5;}", "UnsupportedBodySyntax"),
        ("void F(){true();}", "UnsupportedBodySyntax"),
    ] {
        let value = report(Fixture::new(source.as_bytes()).body("0"), 2);
        assert_eq!(value["source_status"], "ParsedSurface");
        no_tree(&value, expected);
        assert_eq!(value["diagnostics"].as_array().unwrap().len(), 1);
    }
}

#[test]
fn operational_errors_selection_and_legacy_modes_remain_explicit() {
    let source = b"proto native void P(); void F(){return value;}";
    let fixture = Fixture::new(source);
    for index in ["-1", "nope", "184467440737095516160"] {
        let output = fixture.body(index);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
    for args in [
        vec!["scripts/BODY.C", "--guarded-body"],
        vec!["scripts/BODY.C", "--guarded-body", "0", "extra"],
        vec!["scripts/BODY.C", "--unknown", "0"],
    ] {
        let output = fixture.run(&args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
    }
    let value = report(fixture.body("99"), 2);
    no_tree(&value, "InvalidSelection");
    assert!(value["body_span"].is_null());
    for source in [
        b"proto native void F();".as_slice(),
        b"#ifdef ON\nvoid F(){}\n#endif\n".as_slice(),
    ] {
        no_tree(
            &report(Fixture::new(source).body("0"), 2),
            "InvalidSelection",
        );
    }
    assert_eq!(report(fixture.run(&[]), 0)["entry_count"], 2);
    assert_eq!(fixture.run(&["scripts/BODY.C"]).stdout, source);
    let old = report(fixture.run(&["scripts/BODY.C", "--body", "0"]), 0);
    assert_eq!(old["profile"], "BodySurfaceV1");
    assert_eq!(old["node_count"], 3);
    for profile in ["strict", "signatures"] {
        let source = Fixture::new(b"const int N=1; class C { void F(){} }");
        let value = report(
            source.run(&["scripts/BODY.C", "--declarations", profile]),
            0,
        );
        assert_eq!(value["schema"], "dayz-audit.declarations.v1");
        assert_eq!(value["status"], "ParsedSurface");
    }
}

#[test]
fn guarded_cli_depth_budget_rejects_before_projection() {
    let source = format!(
        "void F(){{{}return true;{}}}",
        "if(true){".repeat(17),
        "}".repeat(17)
    );
    let value = report(Fixture::new(source.as_bytes()).body("0"), 2);
    assert_eq!(value["source_status"], "ParsedSurface");
    assert_eq!(value["limits"]["max_depth"], 32);
    assert_eq!(value["limits"]["max_nodes"], 4096);
    assert_eq!(value["limits"]["max_diagnostics"], 1);
    no_tree(&value, "ResourceLimit");
}
