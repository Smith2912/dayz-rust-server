//! Cross-platform (Linux + Windows) clean-room end-to-end tests for README §11:
//! - Matched synthetic `@CF` + `@VPPAdminTools` client/server PBOs (including symlinked Workshop
//!   mod directories) passing `verifySignatures=2` with real RSA-1024 `.bikey`/`.bisign`
//!   verification, plus fail-closed rejection of tampered, untrusted, missing, or extra PBOs.
//! - Deterministic PBO `.c` + `#include` extraction (`3_Game` -> `4_World` -> `5_Mission`),
//!   `'Cprs'` compressed entry extraction, and `-noFilePatching` enforcement.
//! - `@CF` custom RPC dispatch + `@VPPAdminTools` SuperAdmin allow/deny + admin actions
//!   (teleport, heal, spawn, set time, god mode, kick/ban).

use dayz_bootstrap::{
    mod_loader::{
        ScriptExtractLimits, ScriptLayer, assemble_mod_script_bundle,
        build_client_manifest_from_root, build_client_phase_b_manifest_from_root,
        build_mod_rpc_router, extract_mod_scripts, scan_server_mods,
    },
    synthetic_pbo::{
        BuiltSyntheticBisign, BuiltSyntheticPbo, SyntheticPboBuilder, TEST_KEYPAIR_CF,
        TEST_KEYPAIR_DAYZ, TEST_KEYPAIR_ROGUE, TEST_KEYPAIR_VPP,
    },
};
use dayz_config::{beta_config::DedicatedServerConfig, cli_compat::DedicatedCliArgs};
use dayz_enforce::{
    environment::{GameDateTime, WorldEnvironment},
    mission_server::{
        CharacterCreateRequest, MissionLifecycle, PlayerIdentity, VanillaChernarusMission, Vec3,
        WorldDate,
    },
    script_vm::{ModParamValue, ModRpcDecision, VppAction},
};
use dayz_pbo::{
    BikeyMetadata, BisignMetadata, CompressionType, DataSignatureAnswerMessage,
    FileSignatureAnswerMessage, HackedDataMessage, PBO_CHANNEL_MANIFEST, PBO_REJECT_GPROJ_MISMATCH,
    PBO_REJECT_HACKED_DATA, PBO_REJECT_HASH_MISMATCH, PBO_REJECT_INVALID_SIGNATURE,
    PBO_REJECT_MISSING_PBO, PBO_REJECT_UNEXPECTED_PBO, PBO_REJECT_UNTRUSTED_KEY,
    PboManifestEntry, PboManifestMessage, PboSessionVerdict, PboSessionVerifier,
    deterministic_entry_id, encode_structured_segmented_outbound,
};
use dayz_world::{
    WorldReplicationRuntime,
    entity::{EntityKind, MIN_SERVER_STATE_FOR_CREATE, NetworkObjectSpec},
};
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dayz_modded_e2e_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Links `link_path -> target_dir` via a directory symlink on Unix (or copies on Windows when
/// symlink privileges are unavailable so tests stay deterministic everywhere).
fn link_or_copy_dir(target_dir: &Path, link_path: &Path) {
    if let Some(parent) = link_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target_dir, link_path).unwrap();
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target_dir, link_path).is_err() {
            copy_dir_recursive(target_dir, link_path);
        }
    }
}

#[cfg(windows)]
fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap().flatten() {
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir_recursive(&s, &d);
        } else {
            fs::copy(&s, &d).unwrap();
        }
    }
}

struct SignedModPboFixture {
    pbo: BuiltSyntheticPbo,
    sig: BuiltSyntheticBisign,
}

struct SyntheticWorkshopFixture {
    _ws: TempWorkspace,
    server_root: PathBuf,
    client_root: PathBuf,
    cf: SignedModPboFixture,
    vpp: SignedModPboFixture,
    vanilla_bin: SignedModPboFixture,
}

fn build_matched_workshop_fixture(tag: &str) -> SyntheticWorkshopFixture {
    let ws = TempWorkspace::new(tag);
    let workshop_cf = ws.root.join("workshop/1559212036");
    let workshop_vpp = ws.root.join("workshop/1828439124");
    let server_only = ws.root.join("server/@ServerOnly");
    let server_root = ws.root.join("server");
    let client_root = ws.root.join("client");

    for dir in [
        workshop_cf.join("addons"),
        workshop_cf.join("keys"),
        workshop_vpp.join("addons"),
        workshop_vpp.join("keys"),
        server_only.join("addons"),
        server_root.join("dta"),
        server_root.join("addons"),
        server_root.join("keys"),
        client_root.join("dta"),
        client_root.join("addons"),
        client_root.join("!Workshop"),
    ] {
        fs::create_dir_all(dir).unwrap();
    }

    let gproj = b"GameProject { id = \"dayz-cleanroom-1.30.164446\"; }\n";
    fs::write(server_root.join("dayz.gproj"), gproj).unwrap();
    fs::write(client_root.join("dayz.gproj"), gproj).unwrap();

    // Vanilla server/client base PBO signed by `dayz.bikey`.
    let bin_pbo = SyntheticPboBuilder::new()
        .with_prefix("bin")
        .add_file("config.cpp", b"class CfgPatches { class DZ_Data {}; };")
        .build();
    let bin_sig = bin_pbo.sign_bisign(&TEST_KEYPAIR_DAYZ, "dayz", 3);
    for root in [&server_root, &client_root] {
        fs::write(root.join("dta/bin.pbo"), &bin_pbo.pbo_bytes).unwrap();
        fs::write(root.join("dta/bin.pbo.dayz.bisign"), &bin_sig.bisign_bytes).unwrap();
    }
    fs::write(server_root.join("keys/dayz.bikey"), &bin_sig.bikey_bytes).unwrap();

    // Synthetic `@CF` (publishedid = 1559212036) with 3_Game/4_World/5_Mission scripts + `#include`.
    let cf_pbo = SyntheticPboBuilder::new()
        .with_prefix("JM\\CF\\Scripts")
        .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
        .add_file(
            "3_Game\\cf_defs.h",
            b"#define CF_CLEANROOM_VER 130\n#define CF_TAG \"CF_OK\"\n",
        )
        .add_cprs_file(
            "3_Game\\cf_core.c",
            b"#include \"JM/CF/Scripts/3_Game/cf_defs.h\"\nvoid CF_CoreMarker() { Print(CF_TAG); }\n",
        )
        .add_file(
            "4_World\\cf_world.c",
            b"void CF_WorldMarker() { Print(\"CF_WORLD\"); }\n",
        )
        .add_file(
            "5_Mission\\cf_mission.c",
            br#"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        GetRPCManager().SendRPC("CF", "RecieveModList", 1);
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("CF", "SyncCore", 1);
    }
}
"#,
        )
        .build();
    let cf_sig = cf_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
    fs::write(workshop_cf.join("meta.cpp"), "publishedid = 1559212036;\n").unwrap();
    fs::write(workshop_cf.join("addons/scripts.pbo"), &cf_pbo.pbo_bytes).unwrap();
    fs::write(
        workshop_cf.join("addons/scripts.pbo.cf_test.bisign"),
        &cf_sig.bisign_bytes,
    )
    .unwrap();
    fs::write(workshop_cf.join("keys/cf_test.bikey"), &cf_sig.bikey_bytes).unwrap();

    // Synthetic `@VPPAdminTools` (publishedid = 1828439124).
    let vpp_pbo = SyntheticPboBuilder::new()
        .with_prefix("VPPAdminTools")
        .add_file("config.cpp", b"class CfgPatches { class VPPAdminTools {}; };")
        .add_file("3_Game\\vpp_defs.hpp", b"#define VPP_ENABLED 1\n")
        .add_file(
            "5_Mission\\vpp_mission.c",
            br#"
#include "VPPAdminTools/3_Game/vpp_defs.hpp"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        Print("VPPAdminTools:OnInit");
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("VPPAdminTools", "EnableToggles", 1);
    }
}
"#,
        )
        .build();
    let vpp_sig = vpp_pbo.sign_bisign(&TEST_KEYPAIR_VPP, "vpp_test", 3);
    fs::write(workshop_vpp.join("meta.cpp"), "publishedid = 1828439124;\n").unwrap();
    fs::write(
        workshop_vpp.join("addons/VPPAdminTools.pbo"),
        &vpp_pbo.pbo_bytes,
    )
    .unwrap();
    fs::write(
        workshop_vpp.join("addons/VPPAdminTools.pbo.vpp_test.bisign"),
        &vpp_sig.bisign_bytes,
    )
    .unwrap();
    fs::write(
        workshop_vpp.join("keys/vpp_test.bikey"),
        &vpp_sig.bikey_bytes,
    )
    .unwrap();

    // Server-only `-serverMod=@ServerOnly` PBO (must NOT be required from clients).
    let srv_only_pbo = SyntheticPboBuilder::new()
        .with_prefix("ServerOnlyAudit")
        .add_file(
            "config.cpp",
            b"class CfgPatches { class ServerOnlyAudit {}; };",
        )
        .add_file("5_Mission\\audit.c", b"void ServerOnlyAuditInit() {}\n")
        .build();
    fs::write(
        server_only.join("addons/server_audit.pbo"),
        &srv_only_pbo.pbo_bytes,
    )
    .unwrap();

    // Wire symlinked Workshop mod dirs into BOTH server root and client `!Workshop/`.
    link_or_copy_dir(&workshop_cf, &server_root.join("@CF"));
    link_or_copy_dir(&workshop_vpp, &server_root.join("@VPPAdminTools"));
    link_or_copy_dir(&workshop_cf, &client_root.join("!Workshop/@CF"));
    link_or_copy_dir(&workshop_vpp, &client_root.join("!Workshop/@VPPAdminTools"));

    SyntheticWorkshopFixture {
        _ws: ws,
        server_root,
        client_root,
        cf: SignedModPboFixture {
            pbo: cf_pbo,
            sig: cf_sig,
        },
        vpp: SignedModPboFixture {
            pbo: vpp_pbo,
            sig: vpp_sig,
        },
        vanilla_bin: SignedModPboFixture {
            pbo: bin_pbo,
            sig: bin_sig,
        },
    }
}

fn feed_manifest_structured(
    verifier: &mut PboSessionVerifier,
    manifest: &PboManifestMessage,
    transfer_id: u32,
    user_arg: u32,
) -> Option<PboSessionVerdict> {
    let payload = manifest.encode().unwrap();
    let frames = encode_structured_segmented_outbound(
        transfer_id,
        PBO_CHANNEL_MANIFEST,
        user_arg,
        payload.len() as u32,
        CompressionType::Raw,
        &payload,
    )
    .unwrap();
    let mut last_verdict = None;
    for (idx, frame) in frames.iter().enumerate() {
        let step = verifier.on_inbound_frame(frame, 1_010 + idx as u64);
        if step.verdict.is_some() {
            last_verdict = step.verdict;
            break;
        }
    }
    last_verdict
}

#[test]
fn matched_cf_and_vpp_client_server_pbos_with_symlinks_pass_sigver2_and_reject_tampering() {
    let fx = build_matched_workshop_fixture("sigver2");

    // Verify raw cryptographic `.bikey`/`.bisign` integrity directly against each PBO archive.
    for (label, item) in [
        ("vanilla bin.pbo", &fx.vanilla_bin),
        ("@CF scripts.pbo", &fx.cf),
        ("@VPPAdminTools VPPAdminTools.pbo", &fx.vpp),
    ] {
        let bikey = BikeyMetadata::parse(&item.sig.bikey_bytes).unwrap();
        let bisign = BisignMetadata::parse(&item.sig.bisign_bytes).unwrap();
        bisign
            .verify_pbo_reader(&bikey, &mut Cursor::new(&item.pbo.pbo_bytes))
            .unwrap_or_else(|e| panic!("{label} verify_pbo_reader failed: {e}"));
        assert!(bisign.verify_sha1_with_bikey(&bikey, &item.pbo.hash3, 2));
    }

    // Scan server root with symlinked `@CF`, `@VPPAdminTools`, and server-only `@ServerOnly`.
    let scan = scan_server_mods(
        &fx.server_root,
        2,
        &["@CF".to_owned(), "@VPPAdminTools".to_owned()],
        &["@ServerOnly".to_owned()],
    );
    assert_eq!(scan.mods_loaded, vec!["@CF", "@VPPAdminTools", "@ServerOnly"]);
    assert!(scan.client_cfg_patches_addons.iter().any(|a| a == "JM_CF_Scripts"));
    assert!(scan.client_cfg_patches_addons.iter().any(|a| a == "VPPAdminTools"));
    assert!(
        !scan.client_cfg_patches_addons.iter().any(|a| a == "ServerOnlyAudit"),
        "-serverMod CfgPatches must not leak into client MissionHeader addons"
    );

    let engine = scan.engine.expect("PboVerificationEngine built");
    assert_eq!(engine.policy().allowed_bikeys.len(), 3);
    assert!(engine.policy().verify_rsa_signatures);
    let ch_mods = engine.build_challenge_mods().unwrap();
    assert!(ch_mods.mods.iter().any(|m| m.mod_id == -1));
    assert!(ch_mods.mods.iter().any(|m| m.mod_id == 1_559_212_036));
    assert!(ch_mods.mods.iter().any(|m| m.mod_id == 1_828_439_124));

    // Client discovers symlinked `!Workshop\@CF` and `!Workshop\@VPPAdminTools`.
    let client_mods = vec!["!Workshop\\@CF".to_owned(), "!Workshop\\@VPPAdminTools".to_owned()];
    let client_manifest = build_client_manifest_from_root(&fx.client_root, &client_mods).unwrap();
    assert_eq!(client_manifest.entries.len(), 3);

    // 1. Matched client/server full manifest (real RSA sig1 + SHA-1 + gproj) PASSES sigVer=2!
    let mut verifier_ok = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    let start_step = verifier_ok.start(3, 1_000).unwrap();
    assert!(!start_step.outbound_frames.is_empty());
    let verdict = feed_manifest_structured(
        &mut verifier_ok,
        &client_manifest,
        2,
        client_manifest.entries.len() as u32,
    );
    assert_eq!(
        verdict,
        Some(PboSessionVerdict::Approved { verified_count: 3 }),
        "matched @CF + @VPPAdminTools client must pass verifySignatures=2"
    );
    assert!(verifier_ok.is_approved());

    // 2. Follow-up DataSignatureAsk(77)/Answer(78) and FileSignatureAsk(87)/Answer(88) with real RSA sig3 PASS!
    let cf_idx = engine
        .catalog()
        .entries()
        .iter()
        .position(|e| e.name.eq_ignore_ascii_case("scripts.pbo"))
        .unwrap() as i32;
    verifier_ok
        .issue_data_signature_ask(cf_idx, 2, 2_000)
        .unwrap();
    let ans78 = DataSignatureAnswerMessage {
        index: cf_idx,
        filename: "scripts.pbo".to_owned(),
        key_name: "cf_test".to_owned(),
        key_content: fx.cf.sig.bikey_bytes.clone(),
        signature: fx.cf.sig.sig3.to_vec(),
        hash: fx.cf.pbo.hash3.to_vec(),
        version: 3,
        level: 2,
    }
    .encode()
    .unwrap();
    let step78 = verifier_ok.on_inbound_frame(&ans78, 2_050);
    assert!(matches!(step78.verdict, Some(PboSessionVerdict::Approved { .. })));

    verifier_ok
        .issue_file_signature_ask("VPPAdminTools.pbo", 2, 2_100)
        .unwrap();
    let ans88 = FileSignatureAnswerMessage {
        file_name: "VPPAdminTools.pbo".to_owned(),
        key_name: "vpp_test".to_owned(),
        key_content: fx.vpp.sig.bikey_bytes.clone(),
        signature: fx.vpp.sig.sig3.to_vec(),
        data_to_hash: fx.vpp.pbo.hash3.to_vec(),
        version: 3,
        level: 2,
        index: 0,
    }
    .encode()
    .unwrap();
    let step88 = verifier_ok.on_inbound_frame(&ans88, 2_150);
    assert!(matches!(step88.verdict, Some(PboSessionVerdict::Approved { .. })));

    // 3. Anti-cheat HackedData(79) revokes approval fail-closed even after prior approval!
    let hacked = HackedDataMessage {
        hack_type: 2,
        filename: "@CF\\addons\\scripts.pbo".to_owned(),
    }
    .encode()
    .unwrap();
    let hacked_step = verifier_ok.on_inbound_frame(&hacked, 2_200);
    assert!(matches!(
        hacked_step.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_HACKED_DATA,
            ..
        })
    ));

    // 4. Matched retail `.423` Phase B manifest (bank_prefix + hash3 + gproj) PASSES sigVer=2!
    let phase_b = build_client_phase_b_manifest_from_root(&fx.client_root, &client_mods).unwrap();
    let mut verifier_pb = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    verifier_pb.start(4, 1_000).unwrap();
    let pb_verdict = feed_manifest_structured(&mut verifier_pb, &phase_b, 2, phase_b.entries.len() as u32);
    assert!(matches!(pb_verdict, Some(PboSessionVerdict::Approved { .. })));

    // 5. NEGATIVE: Tampered Phase B `hash3` on `@CF` -> MUST reject with PBO_REJECT_HASH_MISMATCH (0x76).
    let mut bad_pb = phase_b.clone();
    bad_pb.entries[0].signature[0] ^= 0xFF;
    let mut v_bad_pb = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_bad_pb.start(5, 1_000).unwrap();
    let rej_pb = feed_manifest_structured(&mut v_bad_pb, &bad_pb, 2, bad_pb.entries.len() as u32);
    assert!(matches!(
        rej_pb,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_HASH_MISMATCH,
            ..
        })
    ));

    // 6. NEGATIVE: Tampered PBO footer SHA-1 on `@CF` -> PBO_REJECT_HASH_MISMATCH (0x76).
    let mut tampered_hash = client_manifest.clone();
    tampered_hash
        .entries
        .iter_mut()
        .find(|e| e.name == b"scripts.pbo")
        .unwrap()
        .hash[0] ^= 0x01;
    let mut v_hash = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_hash.start(6, 1_000).unwrap();
    let rej_hash = feed_manifest_structured(
        &mut v_hash,
        &tampered_hash,
        2,
        tampered_hash.entries.len() as u32,
    );
    assert!(matches!(
        rej_hash,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_HASH_MISMATCH,
            ..
        })
    ));

    // 7. NEGATIVE: Corrupted `.bisign` RSA `sig1` byte on `@VPPAdminTools` -> PBO_REJECT_INVALID_SIGNATURE (0x79).
    let mut tampered_sig = client_manifest.clone();
    let vpp_entry = tampered_sig
        .entries
        .iter_mut()
        .find(|e| e.name == b"VPPAdminTools.pbo")
        .unwrap();
    let sig1_offset = fx.vpp.sig.bikey_bytes.len() + 4;
    vpp_entry.signature[sig1_offset] ^= 0x80;
    let mut v_sig = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_sig.start(7, 1_000).unwrap();
    let rej_sig =
        feed_manifest_structured(&mut v_sig, &tampered_sig, 2, tampered_sig.entries.len() as u32);
    assert!(matches!(
        rej_sig,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_INVALID_SIGNATURE,
            ..
        })
    ));

    // 7b. NEGATIVE: Corrupted `sig3` in FileSignatureAnswer(88) -> PBO_REJECT_INVALID_SIGNATURE (0x79).
    let mut v_sig3 = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_sig3.start(12, 1_000).unwrap();
    v_sig3
        .issue_file_signature_ask("VPPAdminTools.pbo", 2, 1_050)
        .unwrap();
    let mut bad_sig3 = fx.vpp.sig.sig3.to_vec();
    bad_sig3[0] ^= 0x01;
    let bad_ans88 = FileSignatureAnswerMessage {
        file_name: "VPPAdminTools.pbo".to_owned(),
        key_name: "vpp_test".to_owned(),
        key_content: fx.vpp.sig.bikey_bytes.clone(),
        signature: bad_sig3,
        data_to_hash: fx.vpp.pbo.hash3.to_vec(),
        version: 3,
        level: 2,
        index: 0,
    }
    .encode()
    .unwrap();
    let rej_sig3 = v_sig3.on_inbound_frame(&bad_ans88, 1_100);
    assert!(matches!(
        rej_sig3.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_INVALID_SIGNATURE,
            ..
        })
    ));

    // 8. NEGATIVE: Valid RSA `.bisign` signed by untrusted rogue `.bikey` -> PBO_REJECT_UNTRUSTED_KEY (0x78).
    let rogue_sig = fx.cf.pbo.sign_bisign(&TEST_KEYPAIR_ROGUE, "rogue_key", 3);
    let mut untrusted_manifest = client_manifest.clone();
    untrusted_manifest
        .entries
        .iter_mut()
        .find(|e| e.name == b"scripts.pbo")
        .unwrap()
        .signature = rogue_sig.bisign_bytes;
    let mut v_rogue = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_rogue.start(8, 1_000).unwrap();
    let rej_rogue = feed_manifest_structured(
        &mut v_rogue,
        &untrusted_manifest,
        2,
        untrusted_manifest.entries.len() as u32,
    );
    assert!(matches!(
        rej_rogue,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_UNTRUSTED_KEY,
            ..
        })
    ));

    // 9. NEGATIVE: Missing required `@VPPAdminTools` PBO -> PBO_REJECT_MISSING_PBO (0x75).
    let mut missing_manifest = client_manifest.clone();
    missing_manifest
        .entries
        .retain(|e| e.name != b"VPPAdminTools.pbo");
    let mut v_miss = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_miss.start(9, 1_000).unwrap();
    let rej_miss = feed_manifest_structured(
        &mut v_miss,
        &missing_manifest,
        2,
        missing_manifest.entries.len() as u32,
    );
    assert!(matches!(
        rej_miss,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_MISSING_PBO,
            ..
        })
    ));

    // 10. NEGATIVE: Extra unauthorized client PBO -> PBO_REJECT_UNEXPECTED_PBO (0x77).
    let extra_pbo = SyntheticPboBuilder::new()
        .with_prefix("CheatMod")
        .add_file("3_Game\\cheat.c", b"void Cheat() {}\n")
        .build();
    let extra_sig = extra_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
    let mut extra_manifest = client_manifest.clone();
    extra_manifest.entries.push(PboManifestEntry {
        entry_id: deterministic_entry_id("cheat.pbo"),
        name: b"cheat.pbo".to_vec(),
        path: b"@CheatMod\\addons\\cheat.pbo".to_vec(),
        signature: extra_sig.bisign_bytes,
        hash: extra_pbo.footer_sha1.to_vec(),
    });
    let mut v_extra = PboSessionVerifier::new(engine.clone(), scan.config.clone());
    v_extra.start(10, 1_000).unwrap();
    let rej_extra = feed_manifest_structured(
        &mut v_extra,
        &extra_manifest,
        2,
        extra_manifest.entries.len() as u32,
    );
    assert!(matches!(
        rej_extra,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_UNEXPECTED_PBO,
            ..
        })
    ));

    // 11. NEGATIVE: Mismatched `dayz.gproj` CRC32 -> PBO_REJECT_GPROJ_MISMATCH (0x7C).
    let mut bad_gproj = client_manifest;
    bad_gproj.gproj_hash = Some(bad_gproj.gproj_hash.unwrap_or(0) ^ 0xDEAD_BEEF);
    let mut v_gproj = PboSessionVerifier::new(engine, scan.config);
    v_gproj.start(11, 1_000).unwrap();
    let rej_gproj =
        feed_manifest_structured(&mut v_gproj, &bad_gproj, 2, bad_gproj.entries.len() as u32);
    assert!(matches!(
        rej_gproj,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_GPROJ_MISMATCH,
            ..
        })
    ));
}

#[test]
fn pbo_script_extraction_layer_order_includes_and_no_file_patching() {
    let fx = build_matched_workshop_fixture("extract");

    let mission_dir = fx.server_root.join("mpmissions/dayzOffline.chernarusplus");
    fs::create_dir_all(&mission_dir).unwrap();
    fs::write(
        mission_dir.join("custom_defs.h"),
        "#define MISSION_BONUS_ITEM \"TacticalBaconCan\"\n",
    )
    .unwrap();
    fs::write(
        mission_dir.join("init.c"),
        r#"
#include "custom_defs.h"
class CustomMission : MissionServer {
    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        super.StartingEquipSetup(player, clothesChosen);
        player.GetInventory().CreateInInventory(MISSION_BONUS_ITEM);
    }
}
"#,
    )
    .unwrap();

    // Add a loose script override under `<server_root>/scripts/5_Mission/patch.c`.
    fs::create_dir_all(fx.server_root.join("scripts/5_Mission")).unwrap();
    fs::write(
        fx.server_root.join("scripts/5_Mission/patch.c"),
        "void LoosePatchMarker() {}\n",
    )
    .unwrap();

    let scan = scan_server_mods(
        &fx.server_root,
        2,
        &["@CF".to_owned(), "@VPPAdminTools".to_owned()],
        &["@ServerOnly".to_owned()],
    );

    // 1. With `-noFilePatching` enabled (true): loose scripts are ignored, mission includes stay available.
    let locked = extract_mod_scripts(
        &fx.server_root,
        Some(&mission_dir),
        &scan.loaded_mods,
        true,
        &ScriptExtractLimits::default(),
    );
    let layers: Vec<ScriptLayer> = locked.scripts.iter().map(|s| s.layer).collect();
    assert!(
        layers.windows(2).all(|w| w[0] <= w[1]),
        "scripts must be ordered 3_Game -> 4_World -> 5_Mission: {layers:?}"
    );
    let vpaths: Vec<&str> = locked.scripts.iter().map(|s| s.virtual_path.as_str()).collect();
    assert_eq!(
        vpaths,
        vec![
            "JM/CF/Scripts/3_Game/cf_core.c",
            "JM/CF/Scripts/4_World/cf_world.c",
            "JM/CF/Scripts/5_Mission/cf_mission.c",
            "VPPAdminTools/5_Mission/vpp_mission.c",
            "ServerOnlyAudit/5_Mission/audit.c",
        ]
    );
    assert_eq!(locked.loose_files_loaded, 0);
    assert!(locked.includes.contains_key("JM/CF/Scripts/3_Game/cf_defs.h"));
    assert!(locked.includes.contains_key("VPPAdminTools/3_Game/vpp_defs.hpp"));
    assert!(locked.includes.contains_key("custom_defs.h"));
    assert!(
        locked
            .includes
            .contains_key("$CurrentDir:mpmissions/dayzOffline.chernarusplus/custom_defs.h")
    );

    // 2. With `-noFilePatching` disabled (false): loose server patch is also extracted cleanly.
    let patched = extract_mod_scripts(
        &fx.server_root,
        Some(&mission_dir),
        &scan.loaded_mods,
        false,
        &ScriptExtractLimits::default(),
    );
    assert_eq!(patched.loose_files_loaded, 1);
    assert!(
        patched
            .scripts
            .iter()
            .any(|s| s.virtual_path == "scripts/5_Mission/patch.c" && s.is_loose_override)
    );
}

#[test]
fn cf_custom_rpc_and_vpp_superadmin_allow_deny_and_admin_actions() {
    let fx = build_matched_workshop_fixture("rpcs");
    let mission_dir = fx.server_root.join("mpmissions/dayzOffline.chernarusplus");
    let ce_dir = mission_dir.join("ce_override");
    let vpp_super_dir = fx
        .server_root
        .join("profiles/VPPAdminTools/Permissions/SuperAdmins");
    let persistence_dir = fx.server_root.join("storage_1");
    for d in [&ce_dir, &vpp_super_dir, &persistence_dir] {
        fs::create_dir_all(d).unwrap();
    }

    fs::write(
        fx.server_root.join("serverDZ.cfg"),
        r#"
hostname = "Modded Loopback E2E";
maxPlayers = 16;
verifySignatures = 2;
class Missions {
    class DayZ {
        template = "dayzOffline.chernarusplus";
    };
};
"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
    <generator_posbubbles>
      <group name="Coast">
        <pos x="13400.0" y="6.5" z="6200.0" />
      </group>
    </generator_posbubbles>
  </fresh>
</playerspawnpoints>"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("cfgeconomycore.xml"),
        r#"<economycore><ce folder="ce_override"><file name="mod_types.xml" type="types"/></ce></economycore>"#,
    )
    .unwrap();
    fs::write(
        ce_dir.join("mod_types.xml"),
        r#"<types><type name="ModdedAdminRifle"><nominal>2</nominal><lifetime>3600</lifetime><restock>0</restock><min>1</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();

    let superadmin_steam64 = "76561198000001000";
    let regular_steam64 = "76561198000001001";
    fs::write(
        vpp_super_dir.join("SuperAdmins.txt"),
        format!("{superadmin_steam64}\n"),
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &fx.server_root,
        DedicatedCliArgs {
            config_path: Some(fx.server_root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir),
            profiles_dir: Some(fx.server_root.join("profiles")),
            mods: vec!["@CF".to_owned(), "@VPPAdminTools".to_owned()],
            verify_signatures: Some(2),
            no_file_patching: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(cfg.is_vpp_superadmin(superadmin_steam64));
    assert!(!cfg.is_vpp_superadmin(regular_steam64));
    assert!(cfg.types_db().get("ModdedAdminRifle").is_some());

    let scan = scan_server_mods(&fx.server_root, 2, cfg.mods(), cfg.server_mods());
    let bundle = assemble_mod_script_bundle(
        &cfg,
        Some(&fx.server_root),
        &scan.loaded_mods,
        &ScriptExtractLimits::default(),
    );
    assert!(bundle.has_cf && bundle.has_vpp);
    assert!(bundle.extracted.scripts.len() >= 4);

    // 1. `@CF` built-in and custom registered RPCs dispatch cleanly; unknown RPCs fail closed.
    let mut router = build_mod_rpc_router(&cfg);
    router.register_cf_rpc("CustomMod", "SyncWaypoint");
    assert_eq!(
        router.dispatch(regular_steam64, "CF", "RecieveModList", &[ModParamValue::Int(2)]),
        ModRpcDecision::AllowedCfScript {
            mod_name: "CF".to_owned(),
            func_name: "RecieveModList".to_owned(),
        }
    );
    assert_eq!(
        router.dispatch(
            regular_steam64,
            "CustomMod",
            "SyncWaypoint",
            &[ModParamValue::Vec3([4500.0, 20.0, 6200.0])]
        ),
        ModRpcDecision::AllowedCfScript {
            mod_name: "CustomMod".to_owned(),
            func_name: "SyncWaypoint".to_owned(),
        }
    );
    assert!(matches!(
        router.dispatch(regular_steam64, "UnknownMod", "Exploit", &[]),
        ModRpcDecision::DeniedUnknownRpc { .. }
    ));

    // 2. Non-SuperAdmin attempting ANY `@VPPAdminTools` admin RPC MUST fail closed!
    for (func, params) in [
        ("HealPlayer", vec![ModParamValue::Str("uid-target".into())]),
        (
            "TeleportTo",
            vec![
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Vec3([7500.0, 100.0, 7500.0]),
            ],
        ),
        (
            "SpawnItem",
            vec![
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Str("M4A1".into()),
                ModParamValue::Int(1),
            ],
        ),
        (
            "KickPlayer",
            vec![
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Str("unauth".into()),
            ],
        ),
        (
            "GodMode",
            vec![
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Bool(true),
            ],
        ),
    ] {
        let decision = router.dispatch(regular_steam64, "VPPAdminTools", func, &params);
        assert!(
            matches!(decision, ModRpcDecision::DeniedUnauthorized { .. }),
            "non-admin must be denied VPP {func}, got {decision:?}"
        );
    }
    assert_eq!(router.telemetry().denied_unauthorized, 5);

    // 3. SuperAdmin executes HealPlayer, TeleportTo, SpawnItem, SetTime, GodMode, KickPlayer + ban!
    let mut mission = VanillaChernarusMission::default();
    mission.on_init(WorldDate::new(2026, 10, 25, 9, 0)).unwrap();
    let target_id = PlayerIdentity::new("uid-target", 76561198000001001, "SurvivorTarget");
    mission
        .create_character(CharacterCreateRequest::new(
            target_id.clone(),
            Vec3::new(1000.0, 10.0, 1000.0),
            0.0,
        ))
        .unwrap();
    mission.player_sim_mut("uid-target").unwrap().vitals.health = 22.0;

    let mut world = WorldReplicationRuntime::new(MIN_SERVER_STATE_FOR_CREATE, 160.0).unwrap();
    let mut env = WorldEnvironment::default();
    let mut acl = cfg.access_control().clone();

    // HealPlayer
    let heal = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "HealPlayer",
        &[ModParamValue::Str("uid-target".into())],
    );
    assert_eq!(
        heal,
        ModRpcDecision::ExecutedVppAdmin(VppAction::HealPlayer {
            target_uid: "uid-target".to_owned()
        })
    );
    if let ModRpcDecision::ExecutedVppAdmin(VppAction::HealPlayer { target_uid }) = heal {
        let sim = mission.player_sim_mut(&target_uid).unwrap();
        sim.vitals.health = 100.0;
        sim.vitals.blood = 5000.0;
    }
    assert!((mission.player_sim("uid-target").unwrap().vitals.health - 100.0).abs() < 0.01);

    // TeleportTo (and NaN guard)
    assert!(matches!(
        router.dispatch(
            superadmin_steam64,
            "VPPAdminTools",
            "TeleportTo",
            &[
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Vec3([f32::NAN, 10.0, 10.0])
            ]
        ),
        ModRpcDecision::DeniedInvalidArgs { .. }
    ));
    let tp = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "TeleportTo",
        &[
            ModParamValue::Str("uid-target".into()),
            ModParamValue::Vec3([4520.0, 320.0, 10240.0]),
        ],
    );
    if let ModRpcDecision::ExecutedVppAdmin(VppAction::TeleportTo {
        target_uid,
        position,
    }) = tp
    {
        mission.player_sim_mut(&target_uid).unwrap().position =
            Vec3::new(position[0], position[1], position[2]);
    } else {
        panic!("expected TeleportTo action");
    }
    let tp_pos = mission.player_sim("uid-target").unwrap().position;
    assert!((tp_pos.x - 4520.0).abs() < 0.01 && (tp_pos.z - 10240.0).abs() < 0.01);

    // SpawnItem (and excessive quantity guard)
    assert!(matches!(
        router.dispatch(
            superadmin_steam64,
            "VPPAdminTools",
            "SpawnItem",
            &[
                ModParamValue::Str("uid-target".into()),
                ModParamValue::Str("M4A1".into()),
                ModParamValue::Int(500),
            ]
        ),
        ModRpcDecision::DeniedInvalidArgs { .. }
    ));
    let sp = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "SpawnItem",
        &[
            ModParamValue::Str("uid-target".into()),
            ModParamValue::Str("ModdedAdminRifle".into()),
            ModParamValue::Int(2),
        ],
    );
    if let ModRpcDecision::ExecutedVppAdmin(VppAction::SpawnItem {
        classname,
        quantity,
        ..
    }) = sp
    {
        for _ in 0..quantity {
            world
                .spawn_world_object(
                    NetworkObjectSpec {
                        kind: EntityKind::Item,
                        shape: classname.clone(),
                        position: [tp_pos.x, tp_pos.y, tp_pos.z],
                        orientation: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
                        scale: 1.0,
                        parent_net_id: None,
                        local: false,
                        initial_flags: 0,
                    },
                    1_000,
                )
                .unwrap();
        }
    } else {
        panic!("expected SpawnItem action");
    }
    assert_eq!(world.registry().active_count(), 2);

    // SetTime
    let st = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "SetTime",
        &[
            ModParamValue::Int(2026),
            ModParamValue::Int(11),
            ModParamValue::Int(15),
            ModParamValue::Int(14),
            ModParamValue::Int(30),
        ],
    );
    if let ModRpcDecision::ExecutedVppAdmin(VppAction::SetTime {
        year,
        month,
        day,
        hour,
        minute,
    }) = st
    {
        env.set_date_time(GameDateTime::from(WorldDate::new(
            year, month, day, hour, minute,
        )));
    } else {
        panic!("expected SetTime action");
    }
    assert_eq!(env.date_time().hour, 14);
    assert_eq!(env.date_time().minute, 30);

    // GodMode
    let gm = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "GodMode",
        &[
            ModParamValue::Str("uid-target".into()),
            ModParamValue::Bool(true),
        ],
    );
    assert!(matches!(
        gm,
        ModRpcDecision::ExecutedVppAdmin(VppAction::GodMode { enabled: true, .. })
    ));
    assert!(router.is_god_mode("uid-target"));

    // KickPlayer + Ban persistence via AccessControlLists
    let kick = router.dispatch(
        superadmin_steam64,
        "VPPAdminTools",
        "KickPlayer",
        &[
            ModParamValue::Str("uid-target".into()),
            ModParamValue::Str("Rule violation (ban)".into()),
        ],
    );
    assert!(matches!(
        kick,
        ModRpcDecision::ExecutedVppAdmin(VppAction::KickPlayer { .. })
    ));
    acl.add_ban_and_persist(regular_steam64).unwrap();
    assert!(acl.is_banned(regular_steam64));
}

#[test]
fn modded_persistence_roundtrip_rust_and_vanilla_storage_formats() {
    use dayz_enforce::{
        players_db::{
            LoadBlobOutcome, LookupOutcome, PlayersDbBackend,
            migration::VanillaStorageMigrator,
            sqlite_store::{SQLITE_HEADER_MAGIC, SqlitePlayersDb},
            vanilla_ce::{VanillaTypesBin, VanillaVehiclesBin, types_bin_path, vehicles_bin_path},
        },
        storage_file::FilePlayersDb,
        vehicles::{VehicleRuntimeState, decode_vehicle_payload, encode_vehicle_payload},
        world_storage::{
            PersistedChildItem, PersistedWorldObject, WorldObjectKind, WorldObjectStore,
            decode_world_container_payload, encode_world_container_payload,
        },
    };
    use std::process::Command;

    let ws = TempWorkspace::new("persistence_rt");
    let rust_src = ws.root.join("rust_src");
    let vanilla_dir = ws.root.join("vanilla_storage");
    let rust_dst = ws.root.join("rust_reimport");
    let vanilla_dir_2 = ws.root.join("vanilla_reexport");
    fs::create_dir_all(&rust_src).unwrap();

    // 1. Seed Rust `players.bin` + `world_objects.bin` with players, modded loot, container cargo, and a vehicle.
    {
        let mut pdb = FilePlayersDb::open(&rust_src).unwrap();
        let LookupOutcome::CreatedNew { id: p1 } = pdb
            .lookup_or_create_by_uid("76561198000001000")
            .unwrap()
        else {
            panic!("expected new player 1");
        };
        let blob1 = b"DZ_CHAR_V2:superadmin:ModdedAdminRifle:BandageDressing".to_vec();
        pdb.save_player(p1, &blob1).unwrap();

        let LookupOutcome::CreatedNew { id: p2 } = pdb
            .lookup_or_create_by_uid("76561198000001001")
            .unwrap()
        else {
            panic!("expected new player 2");
        };
        let blob2 = vec![0xA5u8; 4_200]; // large blob exercising SQLite overflow page chain
        pdb.save_player(p2, &blob2).unwrap();
        pdb.flush().unwrap();

        let mut wstore = WorldObjectStore::open(&rust_src).unwrap();
        wstore
            .upsert(PersistedWorldObject {
                object_id: 50_001,
                kind: WorldObjectKind::DynamicLoot,
                classname: "ModdedAdminRifle".to_owned(),
                position: [4521.5, 319.25, 10242.0],
                yaw: 1.25,
                health01: 0.92,
                state_flags: 0,
                payload: Vec::new(),
            })
            .unwrap();

        let crate_payload = encode_world_container_payload(
            0.15,
            None,
            &[
                PersistedChildItem {
                    classname: "TacticalBaconCan".to_owned(),
                    health01: 1.0,
                    quantity: Some(1.0),
                    wetness01: 0.0,
                    is_attachment: false,
                },
                PersistedChildItem {
                    classname: "BandageDressing".to_owned(),
                    health01: 0.85,
                    quantity: Some(4.0),
                    wetness01: 0.05,
                    is_attachment: false,
                },
            ],
        );
        wstore
            .upsert(PersistedWorldObject {
                object_id: 50_002,
                kind: WorldObjectKind::StashContainer,
                classname: "WoodenCrate".to_owned(),
                position: [4525.0, 319.0, 10244.5],
                yaw: 0.5,
                health01: 0.95,
                state_flags: 1,
                payload: crate_payload,
            })
            .unwrap();

        let mut veh = VehicleRuntimeState::new_with_defaults(
            50_003,
            "OffroadHatchback",
            [4530.0, 319.0, 10250.0],
            2.1,
        );
        veh.fluids.fuel_l = 28.5;
        veh.fluids.coolant_l = 5.5;
        veh.fluids.oil_l = 3.2;
        veh.parts.has_battery = true;
        veh.parts.has_ignition_plug = true;
        veh.parts.has_radiator = true;
        let veh_payload = encode_vehicle_payload(&veh);
        wstore
            .upsert(PersistedWorldObject {
                object_id: 50_003,
                kind: WorldObjectKind::Vehicle,
                classname: "OffroadHatchback".to_owned(),
                position: [4530.0, 319.0, 10250.0],
                yaw: 2.1,
                health01: 0.88,
                state_flags: 0,
                payload: veh_payload,
            })
            .unwrap();
        wstore.flush().unwrap();
    }

    // 2. Export Rust (`players.bin` + `world_objects.bin`) -> Vanilla (`players.db` + `data/types.bin` + `data/vehicles.bin`).
    let export_report =
        VanillaStorageMigrator::export_vanilla_storage(&rust_src, &vanilla_dir).unwrap();
    assert_eq!(export_report.players_migrated, 2);
    assert_eq!(export_report.world_items_migrated, 2);
    assert_eq!(export_report.containers_migrated, 1);
    assert_eq!(export_report.vehicles_migrated, 1);
    assert!(export_report.players_db_present);
    assert!(export_report.types_bin_present);
    assert!(export_report.vehicles_bin_present);

    // Validate genuine SQLite 3 header, pure-Rust SqlitePlayersDb reader, and CE binaries.
    let players_db_path = vanilla_dir.join("players.db");
    let raw_sqlite = fs::read(&players_db_path).unwrap();
    assert!(raw_sqlite.starts_with(SQLITE_HEADER_MAGIC));
    let sqlite_db = SqlitePlayersDb::open(&vanilla_dir).unwrap();
    assert_eq!(sqlite_db.row_count(), 2);

    assert!(types_bin_path(&vanilla_dir).is_file());
    assert!(vehicles_bin_path(&vanilla_dir).is_file());
    let types_bin = VanillaTypesBin::open(&vanilla_dir).unwrap();
    assert_eq!(types_bin.items.len(), 2);
    let vehicles_bin = VanillaVehiclesBin::open(&vanilla_dir).unwrap();
    assert_eq!(vehicles_bin.vehicles.len(), 1);

    // Run real `sqlite3` CLI (or python stdlib sqlite3) integrity check when available on the host.
    let mut external_sqlite_checked = false;
    for sqlite_bin in ["/opt/android-sdk/platform-tools/sqlite3", "sqlite3", "sqlite3.exe"] {
        if let Ok(output) = Command::new(sqlite_bin)
            .arg(&players_db_path)
            .arg("PRAGMA integrity_check;")
            .output()
            && output.status.success()
        {
            let text = String::from_utf8_lossy(&output.stdout);
            assert_eq!(text.trim(), "ok", "sqlite3 integrity_check failed: {text}");
            external_sqlite_checked = true;
            break;
        }
    }
    if !external_sqlite_checked {
        for py in ["python3", "python"] {
            if let Ok(output) = Command::new(py)
                .args([
                    "-c",
                    "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); print(c.execute('PRAGMA integrity_check;').fetchone()[0])",
                ])
                .arg(&players_db_path)
                .output()
                && output.status.success()
            {
                let text = String::from_utf8_lossy(&output.stdout);
                assert_eq!(text.trim(), "ok", "python sqlite3 integrity_check failed: {text}");
                break;
            }
        }
    }

    // 3. Import Vanilla -> fresh Rust storage directory and verify lossless fidelity!
    let import_report =
        VanillaStorageMigrator::import_vanilla_storage(&vanilla_dir, &rust_dst).unwrap();
    assert_eq!(import_report.players_migrated, 2);
    assert_eq!(import_report.world_items_migrated, 2);
    assert_eq!(import_report.containers_migrated, 1);
    assert_eq!(import_report.vehicles_migrated, 1);

    let mut re_pdb = FilePlayersDb::open(&rust_dst).unwrap();
    let LookupOutcome::AliveExisting { id: rp1 } = re_pdb
        .lookup_or_create_by_uid("76561198000001000")
        .unwrap()
    else {
        panic!("expected restored alive player 1");
    };
    assert_eq!(
        re_pdb.load_blob(rp1).unwrap(),
        LoadBlobOutcome::Loaded {
            data: b"DZ_CHAR_V2:superadmin:ModdedAdminRifle:BandageDressing".to_vec(),
        }
    );
    let LookupOutcome::AliveExisting { id: rp2 } = re_pdb
        .lookup_or_create_by_uid("76561198000001001")
        .unwrap()
    else {
        panic!("expected restored alive player 2");
    };
    assert_eq!(
        re_pdb.load_blob(rp2).unwrap(),
        LoadBlobOutcome::Loaded {
            data: vec![0xA5u8; 4_200],
        }
    );

    let re_world = WorldObjectStore::open(&rust_dst).unwrap();
    assert_eq!(re_world.len(), 3);
    let rifle = re_world.get(50_001).unwrap();
    assert_eq!(rifle.classname, "ModdedAdminRifle");
    assert!((rifle.position[0] - 4521.5).abs() < 0.01);

    let crate_obj = re_world.get(50_002).unwrap();
    assert_eq!(crate_obj.classname, "WoodenCrate");
    let (_, _, children) = decode_world_container_payload(&crate_obj.payload).unwrap();
    assert_eq!(children.len(), 2);
    assert!(children.iter().any(|c| c.classname == "TacticalBaconCan"));
    assert!(children.iter().any(|c| c.classname == "BandageDressing"));

    let veh_obj = re_world.get(50_003).unwrap();
    assert_eq!(veh_obj.classname, "OffroadHatchback");
    let veh_snap = decode_vehicle_payload(&veh_obj.payload).unwrap();
    assert!((veh_snap.fuel_l - 28.5).abs() < 0.1);
    assert!(veh_snap.has_battery && veh_snap.has_ignition_plug && veh_snap.has_radiator);

    // 4. Second export round-trip (`Rust -> Vanilla -> Rust -> Vanilla`) preserves counts cleanly.
    let export2 =
        VanillaStorageMigrator::export_vanilla_storage(&rust_dst, &vanilla_dir_2).unwrap();
    assert_eq!(export2.players_migrated, 2);
    assert_eq!(export2.world_items_migrated, 2);
    assert_eq!(export2.containers_migrated, 1);
    assert_eq!(export2.vehicles_migrated, 1);

    // 5. Corrupted `players.db` MUST fail closed on import.
    let bad_vanilla = ws.root.join("bad_vanilla");
    fs::create_dir_all(&bad_vanilla).unwrap();
    fs::write(bad_vanilla.join("players.db"), b"NOT_A_SQLITE_DB").unwrap();
    assert!(
        VanillaStorageMigrator::import_vanilla_storage(&bad_vanilla, &ws.root.join("bad_out"))
            .is_err()
    );
}

#[test]
fn full_pbo_enforce_vm_includes_modded_classes_add_rpc_and_call_queue_e2e() {
    use dayz_bootstrap::mod_loader::{
        compile_mod_script_bundle, dispatch_allowed_cf_rpc_to_vm, initialize_mod_vm,
        program_has_on_update, tick_mod_vm,
    };
    use dayz_enforce::script_vm::{DEFAULT_VM_MAX_STEPS, EnforceVmRuntime, VmExecContext};

    let ws = TempWorkspace::new("full_enforce_pbo_e2e");
    let workshop_cf = ws.root.join("workshop/1559212036");
    let workshop_vpp = ws.root.join("workshop/1828439124");
    let workshop_trader = ws.root.join("workshop/2000000001");
    let server_root = ws.root.join("server");
    let mission_dir = server_root.join("mpmissions/dayzOffline.chernarusplus");
    let persistence_dir = server_root.join("storage_1");
    let vpp_super_dir = server_root.join("profiles/VPPAdminTools/Permissions/SuperAdmins");

    for dir in [
        workshop_cf.join("addons"),
        workshop_cf.join("keys"),
        workshop_vpp.join("addons"),
        workshop_vpp.join("keys"),
        workshop_trader.join("addons"),
        workshop_trader.join("keys"),
        server_root.join("dta"),
        server_root.join("keys"),
        mission_dir.clone(),
        persistence_dir.clone(),
        vpp_super_dir.clone(),
    ] {
        fs::create_dir_all(dir).unwrap();
    }

    fs::write(server_root.join("dayz.gproj"), b"GameProject { id = \"dayz-1.30\"; }\n").unwrap();
    let bin_pbo = SyntheticPboBuilder::new()
        .with_prefix("bin")
        .add_file("config.cpp", b"class CfgPatches { class DZ_Data {}; };")
        .build();
    let bin_sig = bin_pbo.sign_bisign(&TEST_KEYPAIR_DAYZ, "dayz", 3);
    fs::write(server_root.join("dta/bin.pbo"), &bin_pbo.pbo_bytes).unwrap();
    fs::write(
        server_root.join("dta/bin.pbo.dayz.bisign"),
        &bin_sig.bisign_bytes,
    )
    .unwrap();
    fs::write(server_root.join("keys/dayz.bikey"), &bin_sig.bikey_bytes).unwrap();

    // 1. `@CF` PBO with `#define` header (`3_Game/cf_defs.h`) and `modded class MissionServer`.
    let cf_pbo = SyntheticPboBuilder::new()
        .with_prefix("JM\\CF\\Scripts")
        .add_file("config.cpp", b"class CfgPatches { class JM_CF_Scripts {}; };")
        .add_file(
            "3_Game\\cf_defs.h",
            b"#define CF_SCHEMA_VERSION 2\n#define CF_STARTUP_MSG \"CF_BOOT_OK\"\n",
        )
        .add_cprs_file(
            "3_Game\\cf_types.c",
            br#"
#include "JM/CF/Scripts/3_Game/cf_defs.h"
typedef array<string> TStringArray;
enum EModBootStage {
    STAGE_NONE = 0,
    STAGE_GAME = 1,
    STAGE_MISSION = 2
}
"#,
        )
        .add_file(
            "5_Mission\\cf_mission.c",
            br#"
#include "JM/CF/Scripts/3_Game/cf_defs.h"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        #ifdef SERVER
        Print(CF_STARTUP_MSG);
        GetRPCManager().SendRPC("CF", "RecieveModList", CF_SCHEMA_VERSION);
        #endif
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("CF", "SyncCore", 1);
    }
}
"#,
        )
        .build();
    let cf_sig = cf_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
    fs::write(workshop_cf.join("meta.cpp"), "publishedid = 1559212036;\n").unwrap();
    fs::write(workshop_cf.join("addons/scripts.pbo"), &cf_pbo.pbo_bytes).unwrap();
    fs::write(
        workshop_cf.join("addons/scripts.pbo.cf_test.bisign"),
        &cf_sig.bisign_bytes,
    )
    .unwrap();
    fs::write(workshop_cf.join("keys/cf_test.bikey"), &cf_sig.bikey_bytes).unwrap();

    // 2. `@VPPAdminTools` PBO with `modded class MissionServer`.
    let vpp_pbo = SyntheticPboBuilder::new()
        .with_prefix("VPPAdminTools")
        .add_file("config.cpp", b"class CfgPatches { class VPPAdminTools {}; };")
        .add_file(
            "5_Mission\\vpp_mission.c",
            br#"
modded class MissionServer {
    override void OnInit() {
        super.OnInit();
        Print("VPP_BOOT_OK");
    }
    override void OnClientReady(PlayerIdentity identity, PlayerBase player) {
        super.OnClientReady(identity, player);
        GetRPCManager().SendRPC("VPPAdminTools", "EnableToggles", 1);
    }
}
"#,
        )
        .build();
    let vpp_sig = vpp_pbo.sign_bisign(&TEST_KEYPAIR_VPP, "vpp_test", 3);
    fs::write(workshop_vpp.join("meta.cpp"), "publishedid = 1828439124;\n").unwrap();
    fs::write(
        workshop_vpp.join("addons/VPPAdminTools.pbo"),
        &vpp_pbo.pbo_bytes,
    )
    .unwrap();
    fs::write(
        workshop_vpp.join("addons/VPPAdminTools.pbo.vpp_test.bisign"),
        &vpp_sig.bisign_bytes,
    )
    .unwrap();
    fs::write(
        workshop_vpp.join("keys/vpp_test.bikey"),
        &vpp_sig.bikey_bytes,
    )
    .unwrap();

    // 3. `@TraderMod` Workshop PBO exercising `AddRPC`, `ParamsReadContext.Read`, `Param2`,
    //    `CallLater` repeating timers, `CreateObject`, and `OnUpdate`.
    let trader_pbo = SyntheticPboBuilder::new()
        .with_prefix("TraderMod")
        .add_file("config.cpp", b"class CfgPatches { class TraderMod {}; };")
        .add_file(
            "5_Mission\\trader_mission.c",
            br#"
modded class MissionServer {
    int m_Heartbeats = 0;
    int m_Updates = 0;

    override void OnInit() {
        super.OnInit();
        GetRPCManager().AddRPC("TraderMod", "PurchaseItem", this);
        GetGame().GetCallQueue().CallLater(this.OnTraderHeartbeat, 500, true);
        GetGame().CreateObject("WoodenCrate", Vector(4500, 12, 6200));
        Print("TRADER_BOOT_OK");
    }

    void OnTraderHeartbeat() {
        m_Heartbeats++;
        PrintFormat("TRADER_BEAT:%1", m_Heartbeats);
    }

    void PurchaseItem(CallType type, ParamsReadContext ctx, PlayerIdentity sender, Object target) {
        Param2<string, int> data;
        if (!ctx.Read(data)) {
            return;
        }
        PrintFormat("TRADER_BUY:%1:%2:%3", sender.GetId(), data.param1, data.param2);
        GetRPCManager().SendRPC("TraderMod", "PurchaseReceipt", data.param1, data.param2);
    }

    override void OnUpdate(float timeslice) {
        super.OnUpdate(timeslice);
        m_Updates++;
        if (m_Updates == 1) {
            Print("TRADER_ONUPDATE_OK");
        }
    }
}
"#,
        )
        .build();
    let trader_sig = trader_pbo.sign_bisign(&TEST_KEYPAIR_CF, "cf_test", 3);
    fs::write(workshop_trader.join("meta.cpp"), "publishedid = 2000000001;\n").unwrap();
    fs::write(
        workshop_trader.join("addons/trader_mod.pbo"),
        &trader_pbo.pbo_bytes,
    )
    .unwrap();
    fs::write(
        workshop_trader.join("addons/trader_mod.pbo.cf_test.bisign"),
        &trader_sig.bisign_bytes,
    )
    .unwrap();

    link_or_copy_dir(&workshop_cf, &server_root.join("@CF"));
    link_or_copy_dir(&workshop_vpp, &server_root.join("@VPPAdminTools"));
    link_or_copy_dir(&workshop_trader, &server_root.join("@TraderMod"));

    // Mission-local `#include` header + full custom `init.c` with `CreateCustomMission`,
    // `foreach`, `switch`, `TStringArray`, and `StartingEquipSetup`.
    fs::write(
        mission_dir.join("loadout_defs.h"),
        "#define STARTER_KIT_TIER 2\n#define BONUS_RATION \"TacticalBaconCan\"\n",
    )
    .unwrap();
    fs::write(
        mission_dir.join("init.c"),
        r#"
#include "loadout_defs.h"

void main() {
    Hive ce = CreateHive();
    if (ce) {
        ce.InitOffline();
    }
    GetGame().GetWorld().SetDate(2026, 11, 20, 10, 30);
}

class CustomMission : MissionServer {
    override void OnInit() {
        super.OnInit();
        Print("CUSTOM_MISSION_INIT_OK");
    }

    override void StartingEquipSetup(PlayerBase player, bool clothesChosen) {
        super.StartingEquipSetup(player, clothesChosen);
        TStringArray kit = new TStringArray();
        kit.Insert("BandageDressing");
        switch (STARTER_KIT_TIER) {
            case 2:
                kit.Insert(BONUS_RATION);
                kit.Insert("Canteen");
                break;
            default:
                kit.Insert("Apple");
                break;
        }
        foreach (string item : kit) {
            player.GetInventory().CreateInInventory(item);
        }
    }

    override void OnClientDisconnected(PlayerIdentity identity, PlayerBase player) {
        super.OnClientDisconnected(identity, player);
        PrintFormat("CUSTOM_DC:%1", identity.GetId());
    }
}

Mission CreateCustomMission(string path) {
    Print("CREATE_CUSTOM_MISSION_OK");
    return new CustomMission();
}
"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("cfgplayerspawnpoints.xml"),
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<playerspawnpoints>
  <fresh>
    <spawn_params>
      <min_dist_infected>30.0</min_dist_infected>
      <max_dist_infected>70.0</max_dist_infected>
      <min_dist_player>25.0</min_dist_player>
      <max_dist_player>70.0</max_dist_player>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
    </spawn_params>
    <generator_params>
      <grid_density>4</grid_density>
      <grid_width>40.0</grid_width>
      <grid_height>40.0</grid_height>
      <min_dist_static>0.5</min_dist_static>
      <max_dist_static>2.0</max_dist_static>
      <min_steepness>-45.0</min_steepness>
      <max_steepness>45.0</max_steepness>
    </generator_params>
    <group_params>
      <enablegroups>true</enablegroups>
      <groups_as_regular>false</groups_as_regular>
      <lifetime>360.0</lifetime>
      <counter>-1</counter>
    </group_params>
    <generator_posbubbles>
      <group name="Coast">
        <pos x="13400.0" y="6.5" z="6200.0" />
      </group>
    </generator_posbubbles>
  </fresh>
</playerspawnpoints>"#,
    )
    .unwrap();
    fs::write(
        mission_dir.join("types.xml"),
        r#"<types><type name="Apple"><nominal>4</nominal><lifetime>1800</lifetime><restock>0</restock><min>2</min><quantmin>-1</quantmin><quantmax>-1</quantmax><cost>100</cost><flags count_in_cargo="0" count_in_hoarder="0" count_in_map="1" count_in_player="0" crafted="0" deloot="0"/></type></types>"#,
    )
    .unwrap();
    fs::write(
        server_root.join("serverDZ.cfg"),
        "hostname=\"Full Enforce E2E\"; maxPlayers=16; verifySignatures=2; class Missions { class DayZ { template=\"dayzOffline.chernarusplus\"; }; };",
    )
    .unwrap();
    fs::write(
        vpp_super_dir.join("SuperAdmins.txt"),
        "76561198000001000\n",
    )
    .unwrap();

    let cfg = DedicatedServerConfig::load_from_server_root(
        &server_root,
        DedicatedCliArgs {
            config_path: Some(server_root.join("serverDZ.cfg")),
            persistence_dir: Some(persistence_dir),
            profiles_dir: Some(server_root.join("profiles")),
            mods: vec![
                "@CF".to_owned(),
                "@VPPAdminTools".to_owned(),
                "@TraderMod".to_owned(),
            ],
            verify_signatures: Some(2),
            no_file_patching: true,
            ..Default::default()
        },
    )
    .unwrap();

    // Scan mods, assemble PBO `.c` + `#include` bundle, and compile with `compile_bundle_with_includes`!
    let scan = scan_server_mods(&server_root, 2, cfg.mods(), cfg.server_mods());
    assert_eq!(scan.mods_loaded, vec!["@CF", "@VPPAdminTools", "@TraderMod"]);

    let bundle = assemble_mod_script_bundle(
        &cfg,
        Some(&server_root),
        &scan.loaded_mods,
        &ScriptExtractLimits::default(),
    );
    assert!(bundle.has_disk_init_c);
    assert!(bundle.includes.contains_key("JM/CF/Scripts/3_Game/cf_defs.h"));
    assert!(bundle.includes.contains_key("loadout_defs.h"));

    let (program, used_disk_init) = compile_mod_script_bundle(&bundle);
    assert!(used_disk_init, "custom init.c + PBO scripts must compile cleanly");
    assert!(program_has_on_update(&program));
    assert_eq!(
        program.enum_value(Some("EModBootStage"), "STAGE_MISSION"),
        Some(2)
    );

    let mut vm = EnforceVmRuntime::new(DEFAULT_VM_MAX_STEPS * 4);
    let mut ctx = VmExecContext::default();
    let mut router = build_mod_rpc_router(&cfg);

    let init_hooks = initialize_mod_vm(
        &program,
        &mut vm,
        &mut ctx,
        &mut router,
        "mpmissions\\dayzOffline.chernarusplus",
    );
    assert!(init_hooks >= 2);
    assert!(ctx.hive_initialized);
    assert_eq!(ctx.world_date.year, 2026);
    assert_eq!(ctx.world_date.month, 11);
    assert_eq!(ctx.world_date.day, 20);
    assert!(ctx.spawned_objects.iter().any(|(n, _)| n == "WoodenCrate"));

    // Verify deterministic `modded class MissionServer` boot order across all 3 mods + custom init.c.
    let expected_markers = [
        "CREATE_CUSTOM_MISSION_OK",
        "CF_BOOT_OK",
        "VPP_BOOT_OK",
        "TRADER_BOOT_OK",
        "CUSTOM_MISSION_INIT_OK",
    ];
    for marker in expected_markers {
        assert!(
            ctx.print_log.iter().any(|l| l == marker),
            "missing expected Enforce marker '{marker}' in {:?}",
            ctx.print_log
        );
    }

    // Verify `GetRPCManager().AddRPC("TraderMod", "PurchaseItem", this)` was auto-synced into `ModRpcRouter`!
    let rpc_params = vec![ModParamValue::Str("Canteen".into()), ModParamValue::Int(3)];
    assert_eq!(
        router.dispatch("76561198000001001", "TraderMod", "PurchaseItem", &rpc_params),
        ModRpcDecision::AllowedCfScript {
            mod_name: "TraderMod".to_owned(),
            func_name: "PurchaseItem".to_owned(),
        }
    );
    ctx.emitted_cf_rpcs.clear();
    let layers = dispatch_allowed_cf_rpc_to_vm(
        &program,
        &mut vm,
        &mut ctx,
        "TraderMod",
        "PurchaseItem",
        "76561198000001001",
        &rpc_params,
    );
    assert_eq!(layers, 1);
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "TRADER_BUY:76561198000001001:Canteen:3")
    );
    assert!(ctx.emitted_cf_rpcs.iter().any(|c| {
        c.mod_name == "TraderMod"
            && c.func_name == "PurchaseReceipt"
            && c.params == rpc_params
    }));

    // Verify `StartingEquipSetup` runs custom `init.c` (`foreach`, `switch`, `#include` macro).
    ctx.player_uid = "76561198000001001".to_owned();
    ctx.starting_inventory.clear();
    let equip_out = vm
        .run_mission_hook(&program, "StartingEquipSetup", &mut ctx)
        .unwrap();
    assert!(equip_out.executed_layers >= 1);
    assert_eq!(
        ctx.starting_inventory,
        vec![
            "BandageDressing".to_owned(),
            "TacticalBaconCan".to_owned(),
            "Canteen".to_owned(),
        ]
    );

    // Verify `tick_mod_vm` drives `CallLater` timers (500ms repeating) AND `OnUpdate`.
    assert_eq!(vm.pending_call_queue_len(), 1);
    let hits1 = tick_mod_vm(&program, &mut vm, &mut ctx, 250, true);
    assert!(hits1 >= 1);
    assert!(ctx.print_log.iter().any(|l| l == "TRADER_ONUPDATE_OK"));
    assert!(!ctx.print_log.iter().any(|l| l == "TRADER_BEAT:1"));

    let hits2 = tick_mod_vm(&program, &mut vm, &mut ctx, 300, true);
    assert!(hits2 >= 2);
    assert!(ctx.print_log.iter().any(|l| l == "TRADER_BEAT:1"));

    let _ = tick_mod_vm(&program, &mut vm, &mut ctx, 500, true);
    assert!(ctx.print_log.iter().any(|l| l == "TRADER_BEAT:2"));

    // Verify `OnClientDisconnected` executes across mission chain cleanly.
    let dc_out = vm
        .run_mission_hook(&program, "OnClientDisconnected", &mut ctx)
        .unwrap();
    assert!(dc_out.executed_layers >= 1);
    assert!(
        ctx.print_log
            .iter()
            .any(|l| l == "CUSTOM_DC:76561198000001001")
    );

    // Verify malformed custom `init.c` falls back gracefully to builtin `init.c` without panicking.
    let mut bad_bundle = bundle;
    bad_bundle.init_c_source = "class Broken { void Foo( { ###".to_owned();
    let (_fallback_prog, used_disk) = compile_mod_script_bundle(&bad_bundle);
    assert!(!used_disk);
}


