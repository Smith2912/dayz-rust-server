use dayz_pbo::*;
use sha1::{Digest, Sha1};
use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("dayz_pbo_session_test_{label}_{pid}_{nanos}"));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_pbo_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut data = Vec::new();
    for &(name, payload) in entries {
        data.extend_from_slice(name.as_bytes());
        data.push(0);
        for field in [0u32, 0, 0, 0, payload.len() as u32] {
            data.extend_from_slice(&field.to_le_bytes());
        }
    }
    data.extend_from_slice(&[0u8; 21]);
    for &(_, payload) in entries {
        data.extend_from_slice(payload);
    }
    let digest: [u8; 20] = Sha1::digest(&data).into();
    data.push(0);
    data.extend_from_slice(&digest);
    data
}

fn make_bikey_bytes(key_name: &str, seed: u8) -> Vec<u8> {
    let mut blob = Vec::with_capacity(148);
    blob.extend_from_slice(&0x0000_0006u32.to_le_bytes());
    blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
    blob.extend_from_slice(b"RSA1");
    blob.extend_from_slice(&1024u32.to_le_bytes());
    blob.extend_from_slice(&65537u32.to_le_bytes());
    blob.extend(std::iter::repeat_n(seed, 128));

    let mut out = Vec::new();
    out.extend_from_slice(key_name.as_bytes());
    out.push(0);
    out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&blob);
    out
}

fn make_bisign_bytes(key_name: &str, seed: u8, version: u32, sig_seed: u8) -> Vec<u8> {
    let mut out = make_bikey_bytes(key_name, seed);
    out.extend_from_slice(&128u32.to_le_bytes());
    out.extend(std::iter::repeat_n(sig_seed, 128));
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&128u32.to_le_bytes());
    out.extend(std::iter::repeat_n(sig_seed.wrapping_add(1), 128));
    out.extend_from_slice(&128u32.to_le_bytes());
    out.extend(std::iter::repeat_n(sig_seed.wrapping_add(2), 128));
    out
}

fn build_server_root(label: &str) -> (TempRoot, [u8; 20], Vec<u8>, Vec<u8>) {
    let root = TempRoot::new(label);
    fs::create_dir_all(root.path.join("dta")).unwrap();
    fs::create_dir_all(root.path.join("addons")).unwrap();
    fs::create_dir_all(root.path.join("keys")).unwrap();

    let bin_bytes = make_pbo_bytes(&[("config.bin", b"dayz-bin")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let bikey = make_bikey_bytes("dayz", 0x33);
    let bisign = make_bisign_bytes("dayz", 0x33, 3, 0x77);

    fs::write(root.path.join("dta").join("bin.pbo"), &bin_bytes).unwrap();
    fs::write(root.path.join("dta").join("bin.pbo.dayz.bisign"), &bisign).unwrap();
    fs::write(root.path.join("keys").join("dayz.bikey"), &bikey).unwrap();

    (root, bin_sha, bikey, bisign)
}

#[test]
fn session_verifier_from_server_root_modes_and_disabled_flow() {
    assert_eq!(
        SigVerMode::from_verify_signatures(0),
        Ok(SigVerMode::Disabled)
    );
    assert_eq!(
        SigVerMode::from_verify_signatures(1),
        Ok(SigVerMode::AllowlistedBisign)
    );
    assert_eq!(
        SigVerMode::from_verify_signatures(2),
        Ok(SigVerMode::Strict)
    );
    assert!(SigVerMode::from_verify_signatures(3).is_err());

    let (root, bin_sha, _bikey, bisign) = build_server_root("disabled");

    // 1. Disabled mode approves immediately on start() with zero challenge frames.
    let mut disabled = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            mode: SigVerMode::Disabled,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    let step = disabled.start(3, 1_000).unwrap();
    assert!(step.outbound_frames.is_empty());
    assert!(disabled.is_approved());
    assert_eq!(
        step.verdict,
        Some(PboSessionVerdict::Approved { verified_count: 1 })
    );
    assert_eq!(
        disabled.start(3, 1_001),
        Err(PboSessionVerifierError::AlreadyStarted)
    );

    // Even when Disabled, an explicit HackedData(79) frame revokes approval fail-closed!
    let hacked = HackedDataMessage {
        hack_type: 2,
        filename: "addons\\bad.pbo".to_owned(),
    }
    .encode()
    .unwrap();
    let revoked = disabled.on_inbound_frame(&hacked, 1_005);
    assert!(disabled.is_rejected());
    assert!(matches!(
        revoked.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_HACKED_DATA,
            ..
        })
    ));

    // 2. HashOnly mode approves manifest without bisign bytes.
    let mut hash_only = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            mode: SigVerMode::HashOnly,
            framing: ChallengeFraming::RawMagic,
            expected_gproj_hash: Some(0x1122_3344),
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    let start_step = hash_only.start(3, 2_000).unwrap();
    assert_eq!(start_step.outbound_frames.len(), 2);
    assert_eq!(
        &start_step.outbound_frames[0][0..4],
        &MAGIC_COMPRESSED_DATA.to_le_bytes()
    );
    assert_eq!(
        &start_step.outbound_frames[1][0..4],
        &MAGIC_COMPRESSED_DATA.to_le_bytes()
    );

    let manifest = PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("bin.pbo"),
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: Vec::new(),
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0x1122_3344),
    };
    let raw_frames = manifest.encode_segmented_raw(5, 0).unwrap();
    let done = hash_only.on_inbound_frame(&raw_frames[0], 2_050);
    assert!(hash_only.is_approved());
    assert_eq!(
        done.verdict,
        Some(PboSessionVerdict::Approved { verified_count: 1 })
    );

    // 3. Strict mode rejects unsigned manifest (`0x79`) and approves valid bisign manifest.
    let mut strict_bad = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    strict_bad.start(3, 3_000).unwrap();
    let bad_payload = manifest.encode().unwrap();
    let bad_structured = encode_structured_segmented_outbound(
        9,
        PBO_CHANNEL_MANIFEST,
        0,
        bad_payload.len() as u32,
        CompressionType::Raw,
        &bad_payload,
    )
    .unwrap();
    let rej = strict_bad.on_inbound_frame(&bad_structured[0], 3_010);
    assert!(strict_bad.is_rejected());
    assert!(matches!(
        rej.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_INVALID_SIGNATURE,
            ..
        })
    ));
    assert!(!rej.outbound_frames.is_empty());

    let mut strict_ok = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            expected_gproj_hash: Some(0x5566_7788),
            verify_rsa_signatures: false,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    let s_start = strict_ok.start(4, 4_000).unwrap();
    assert_eq!(
        StructuredPboMessage::decode(&s_start.outbound_frames[0])
            .unwrap()
            .eid(),
        EID_COMPRESSED_DATA
    );
    let ok_manifest = PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("bin.pbo"),
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: bisign,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0x5566_7788),
    };
    let ok_payload = ok_manifest.encode().unwrap();
    let ok_frames = encode_structured_segmented_outbound(
        10,
        PBO_CHANNEL_MANIFEST,
        0,
        ok_payload.len() as u32,
        CompressionType::Raw,
        &ok_payload,
    )
    .unwrap();
    assert!(ok_frames.len() >= 2);
    for (i, frame) in ok_frames.iter().enumerate() {
        let step = strict_ok.on_inbound_frame(frame, 4_010 + i as u64);
        if i + 1 < ok_frames.len() {
            assert!(!strict_ok.is_terminal());
            assert!(step.verdict.is_none());
        } else {
            assert!(strict_ok.is_approved());
            assert_eq!(
                step.verdict,
                Some(PboSessionVerdict::Approved { verified_count: 1 })
            );
            // Retail `.423` never emits Channel 2 Verdict on approval.
            assert!(step.outbound_frames.is_empty());
        }
    }
}

#[test]
fn session_verifier_handles_data_and_file_signature_asks_timeouts_and_rejection_codes() {
    let (root, bin_sha, bikey, bisign) = build_server_root("asks_and_timeouts");

    // 1. Timed DataSignatureAsk(77) -> DataSignatureAnswer(78) -> FileSignatureAsk(87) -> FileSignatureAnswer(88)
    let mut verifier = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            challenge_timeout_ms: 10_000,
            ask_timeout_ms: 5_000,
            verify_rsa_signatures: false,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    verifier.start(3, 1_000).unwrap();

    let ask_step = verifier.issue_data_signature_ask(0, 2, 1_100).unwrap();
    assert_eq!(ask_step.outbound_frames.len(), 1);
    assert_eq!(
        StructuredPboMessage::decode(&ask_step.outbound_frames[0]).unwrap(),
        StructuredPboMessage::DataSignatureAsk(DataSignatureAskMessage { index: 0, level: 2 })
    );
    assert!(verifier.poll_timeout(6_099).is_none());

    let answer_78 = DataSignatureAnswerMessage {
        index: 0,
        filename: "bin.pbo".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: bikey.clone(),
        signature: bisign.clone(),
        hash: bin_sha.to_vec(),
        version: 3,
        level: 2,
    }
    .encode()
    .unwrap();
    let step_78 = verifier.on_inbound_frame(&answer_78, 1_500);
    assert!(verifier.is_approved());
    assert_eq!(
        step_78.verdict,
        Some(PboSessionVerdict::Approved { verified_count: 1 })
    );

    // Follow-up FileSignatureAsk(87) -> FileSignatureAnswer(88)
    let f_ask = verifier.issue_file_signature_ask("dta\\bin.pbo", 2, 2_000).unwrap();
    assert_eq!(
        StructuredPboMessage::decode(&f_ask.outbound_frames[0]).unwrap(),
        StructuredPboMessage::FileSignatureAsk(FileSignatureAskMessage {
            file: "dta\\bin.pbo".to_owned(),
            level: 2,
        })
    );
    let answer_88 = FileSignatureAnswerMessage {
        file_name: "dta\\bin.pbo".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: bikey,
        signature: bisign,
        data_to_hash: bin_sha.to_vec(),
        version: 3,
        level: 2,
        index: 0,
    }
    .encode()
    .unwrap();
    let step_88 = verifier.on_inbound_frame(&answer_88, 2_200);
    assert!(verifier.is_approved());
    assert_eq!(
        step_88.verdict,
        Some(PboSessionVerdict::Approved { verified_count: 1 })
    );

    // 2. Timeout fails closed with PBO_REJECT_TIMEOUT (0x80)
    let mut timeout_v = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            challenge_timeout_ms: 1_000,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    timeout_v.start(3, 5_000).unwrap();
    assert!(timeout_v.poll_timeout(5_999).is_none());
    let expired = timeout_v.poll_timeout(6_000).unwrap();
    assert!(timeout_v.is_rejected());
    assert!(matches!(
        expired.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_TIMEOUT,
            ..
        })
    ));

    // 3. Empty catalog fails closed with PBO_REJECT_INVALID_CONTEXT (0x70)
    let mut empty_v = PboSessionVerifier::new(
        PboVerificationEngine::new(PboCatalog::new(), PboVerificationPolicy::default()),
        PboSessionVerifierConfig::default(),
    );
    let empty_step = empty_v.start(3, 0).unwrap();
    assert!(empty_v.is_rejected());
    assert!(matches!(
        empty_step.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_INVALID_CONTEXT,
            ..
        })
    ));

    // 4. Protocol violation: mismatched DataSignatureAnswer index -> 0x86
    let mut proto_v = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    proto_v.start(3, 1_000).unwrap();
    proto_v.issue_data_signature_ask(0, 2, 1_010).unwrap();
    let wrong_idx = DataSignatureAnswerMessage {
        index: 99,
        filename: "bin.pbo".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: Vec::new(),
        signature: Vec::new(),
        hash: Vec::new(),
        version: 3,
        level: 2,
    }
    .encode()
    .unwrap();
    let proto_rej = proto_v.on_inbound_frame(&wrong_idx, 1_020);
    assert!(proto_v.is_rejected());
    assert!(matches!(
        proto_rej.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_PROTOCOL_VIOLATION,
            ..
        })
    ));

    // 5. Untrusted key / hash mismatch / missing PBO / unexpected PBO codes map to 0x75..0x78
    let mut untrusted_v = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    untrusted_v.start(3, 1_000).unwrap();
    untrusted_v.issue_data_signature_ask(0, 2, 1_010).unwrap();
    let evil_ans = DataSignatureAnswerMessage {
        index: 0,
        filename: "bin.pbo".to_owned(),
        key_name: "evil".to_owned(),
        key_content: make_bikey_bytes("evil", 0x99),
        signature: make_bisign_bytes("evil", 0x99, 3, 0x44),
        hash: bin_sha.to_vec(),
        version: 3,
        level: 2,
    }
    .encode()
    .unwrap();
    let evil_rej = untrusted_v.on_inbound_frame(&evil_ans, 1_020);
    assert!(matches!(
        evil_rej.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_UNTRUSTED_KEY,
            ..
        })
    ));
}

#[test]
#[ignore = "requires local DayZServer installation under C:\\Program Files (x86)\\Steam\\steamapps\\common\\DayZServer"]
fn local_dayz_server_session_verifier_smoke_test() {
    let root = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer");
    let mut verifier = PboSessionVerifier::from_server_root(
        &root,
        PboSessionVerifierConfig {
            mode: SigVerMode::Strict,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    assert_eq!(verifier.engine().catalog().len(), 160);
    let ai_nasdara_hash37 = verifier
        .engine()
        .catalog()
        .get_by_name("ai_nasdara.pbo")
        .expect("catalog must include nasdara/addons/ai_nasdara.pbo")
        .prefix_hash37;
    let worlds_sakhal = verifier
        .engine()
        .catalog()
        .get_by_name("worlds_sakhal.ebo")
        .expect("catalog must include sakhal/addons/worlds_sakhal.ebo");
    assert_eq!(worlds_sakhal.bank_prefix, "DZ\\worlds\\sakhal\\world\\");
    assert!(!worlds_sakhal.bisigns.is_empty());
    let worlds_sakhal_hash37 = worlds_sakhal.prefix_hash37;
    let worlds_nasdara = verifier
        .engine()
        .catalog()
        .get_by_name("worlds_nasdara.ebo")
        .expect("catalog must include nasdara/addons/worlds_nasdara.ebo");
    assert_eq!(worlds_nasdara.bank_prefix, "DZ\\worlds\\nasdara\\world\\");
    assert!(!worlds_nasdara.bisigns.is_empty());
    let worlds_nasdara_hash37 = worlds_nasdara.prefix_hash37;
    assert_eq!(
        verifier.engine().policy().expected_gproj_hash,
        Some(0xFCE1_BC6E)
    );
    assert!(verifier.engine().policy().allowed_bikeys.get_by_name("dayz").is_some());
    let step = verifier.start(3, 1_000).unwrap();
    assert!(!step.outbound_frames.is_empty());
    assert!(matches!(
        verifier.state(),
        PboSessionState::AwaitingManifest { .. }
    ));

    // Reassemble outbound Ch0 (.bikey entries) and Ch1 Phase A (mod_id = -1 + hash37 tokens).
    let mut rx = SegmentedDataReceiver::new();
    let mut completed = Vec::new();
    for frame in &step.outbound_frames {
        let s = StructuredPboMessage::decode(frame).unwrap();
        let w = s.to_segmented_wire_message().unwrap().unwrap();
        if let Some(done) = rx.feed(w).unwrap() {
            completed.push(done);
        }
    }
    assert_eq!(completed.len(), 2);
    assert_eq!(completed[0].channel_id, PBO_CHANNEL_CHALLENGE);
    let ch0 = PboChallengeMessage::decode(&completed[0].payload).unwrap();
    let dayz_key = ch0
        .entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(b"dayz"))
        .expect("Ch0 must contain dayz.bikey");
    assert_eq!(dayz_key.hash.len(), 157);

    assert_eq!(completed[1].channel_id, PBO_CHANNEL_MANIFEST);
    let phase_a = PboChallengeModsMessage::decode(&completed[1].payload).unwrap();
    assert_eq!(phase_a.gproj_hash, 0xFCE1_BC6E);
    let base_bucket = phase_a
        .mods
        .iter()
        .find(|b| b.mod_id == -1)
        .expect("Ch1 Phase A must include mod_id = -1 bucket");
    assert_eq!(base_bucket.pbo_hashes.len(), 160);
    assert!(base_bucket.pbo_hashes.contains(&0xAB3C_8FBC)); // addons\ai.pbo ("DZ\AI\")
    assert!(base_bucket.pbo_hashes.contains(&0x004E_005D)); // dta\bin.pbo ("bin\")
    assert!(base_bucket.pbo_hashes.contains(&0x0B67_609D)); // dta\core.pbo ("Core\")
    assert!(base_bucket.pbo_hashes.contains(&ai_nasdara_hash37)); // nasdara\addons\ai_nasdara.pbo
    assert!(base_bucket.pbo_hashes.contains(&worlds_sakhal_hash37)); // sakhal\addons\worlds_sakhal.ebo
    assert!(base_bucket.pbo_hashes.contains(&worlds_nasdara_hash37)); // nasdara\addons\worlds_nasdara.ebo

    // Verify all 158 stock .pbo entries compute valid hash3 (incl. exact ground-truth ai.pbo & scripts.pbo),
    // and both .ebo entries have hash3 == None, then roundtrip all 160 through Ch1 Phase B!
    let mut pbo_count = 0usize;
    let mut ebo_count = 0usize;
    let mut phase_b_entries = Vec::with_capacity(160);
    for entry in verifier.engine().catalog().entries() {
        if entry.name.ends_with(".ebo") {
            ebo_count += 1;
            assert!(entry.hash3.is_none());
        } else {
            pbo_count += 1;
            assert!(entry.hash3.is_some(), "missing hash3 for {}", entry.relative_path);
        }
        phase_b_entries.push(PboManifestEntry {
            entry_id: 0,
            name: entry.bank_prefix.as_bytes().to_vec(),
            path: b"dayz".to_vec(),
            signature: entry.hash3.unwrap_or([0x11; 20]).to_vec(),
            hash: entry.relative_path.as_bytes().to_vec(),
        });
    }
    assert_eq!(pbo_count, 158);
    assert_eq!(ebo_count, 2);

    let ai_entry = verifier.engine().catalog().get_by_bank_prefix("DZ\\AI\\").unwrap();
    let expected_gnihton: [u8; 20] = Sha1::digest(b"gnihton").into();
    assert_eq!(ai_entry.hash3.unwrap(), expected_gnihton);
    let ai_archive = Archive::parse_header_from_reader(
        &mut fs::File::open(root.join("addons").join("ai.pbo")).unwrap(),
    )
    .unwrap();
    let mut fl_names: Vec<String> = ai_archive
        .entries
        .iter()
        .filter(|e| e.stored_size > 0 || e.original_size > 0)
        .map(|e| e.name.to_ascii_lowercase())
        .collect();
    fl_names.sort();
    let mut fl_hasher = Sha1::new();
    for name in &fl_names {
        fl_hasher.update(name.as_bytes());
    }
    let fl_sha1: [u8; 20] = fl_hasher.finalize().into();
    let mut h3_hasher = Sha1::new();
    h3_hasher.update(expected_gnihton);
    h3_hasher.update(fl_sha1);
    h3_hasher.update(ai_entry.bank_prefix.as_bytes());
    let expected_h3: [u8; 20] = h3_hasher.finalize().into();
    let dayz_bikey = verifier.engine().policy().allowed_bikeys.get_by_name("dayz").unwrap();
    assert!(dayz_bikey.verify_pkcs1_sha1(ai_entry.bisigns[0].sig3(), &expected_h3));
    let scripts_entry = verifier
        .engine()
        .catalog()
        .get_by_bank_prefix("scripts\\")
        .unwrap();
    assert_eq!(
        encode_sha1_hex(&scripts_entry.hash3.unwrap()),
        "86edea0a88224d0b0b2a7a9bdb8c2bb2fe880edf"
    );

    let phase_b_payload = PboManifestMessage {
        entries: phase_b_entries,
        gproj_hash: Some(0xFCE1_BC6E),
    }
    .encode()
    .unwrap();
    let phase_b_frames = encode_structured_segmented_outbound(
        2,
        PBO_CHANNEL_MANIFEST,
        160,
        phase_b_payload.len() as u32,
        CompressionType::Raw,
        &phase_b_payload,
    )
    .unwrap();
    let mut phase_b_step = None;
    for (idx, frame) in phase_b_frames.iter().enumerate() {
        phase_b_step = Some(verifier.on_inbound_frame(frame, 1_100 + idx as u64));
    }
    let final_step = phase_b_step.unwrap();
    assert!(verifier.is_approved(), "retail Phase B 160-bank reject: {:?}", final_step.verdict);
    assert!(final_step.outbound_frames.is_empty());
}

#[test]
fn session_verifier_retail_phase_a_and_phase_b_wire_contract() {
    let root = build_server_root("retail_live_contract").0;
    let gproj_bytes = b"Project { id=\"dayz\"; }\n";
    let expected_gproj = bohemia_crc32(gproj_bytes);
    fs::write(root.path.join("dayz.gproj"), gproj_bytes).unwrap();

    let mut verifier = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            enforce_transfer_id: true,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    assert_eq!(verifier.engine().policy().expected_gproj_hash, Some(expected_gproj));

    let start_step = verifier.start(7, 10_000).unwrap();
    assert_eq!(start_step.outbound_frames.len(), 2);

    // Decode Ch0 (user_arg = 1 PBO) and Ch1 Phase A (user_arg = 0 mods, gproj_hash matches dayz.gproj).
    let mut rx = SegmentedDataReceiver::new();
    let ch0_msg = StructuredPboMessage::decode(&start_step.outbound_frames[0]).unwrap();
    let ch0_wire = ch0_msg.to_segmented_wire_message().unwrap().unwrap();
    let ch0_done = rx.feed(ch0_wire).unwrap().unwrap();
    assert_eq!(ch0_done.channel_id, PBO_CHANNEL_CHALLENGE);
    assert_eq!(ch0_done.user_arg, 1);

    let ch1_a_msg = StructuredPboMessage::decode(&start_step.outbound_frames[1]).unwrap();
    let ch1_a_wire = ch1_a_msg.to_segmented_wire_message().unwrap().unwrap();
    let ch1_a_done = rx.feed(ch1_a_wire).unwrap().unwrap();
    assert_eq!(ch1_a_done.channel_id, PBO_CHANNEL_MANIFEST);
    assert_eq!(ch1_a_done.user_arg, 1);
    let mods_msg = PboChallengeModsMessage::decode(&ch1_a_done.payload).unwrap();
    assert_eq!(mods_msg.gproj_hash, expected_gproj);
    assert_eq!(mods_msg.mods.len(), 1);
    assert_eq!(mods_msg.mods[0].mod_id, -1);
    assert_eq!(mods_msg.mods[0].pbo_hashes, vec![bohemia_prefix_hash37("bin\\")]);
    let expected_transfer_id = ch1_a_done.transfer_id;

    // Inbound Ch0 echo must be ignored cleanly without triggering 0x86 kick.
    let echo_ch0 = PboChallengeMessage {
        entries: vec![PboChallengeEntry {
            name: b"bin.pbo".to_vec(),
            hash: vec![0xAA; 20],
        }],
    }
    .encode()
    .unwrap();
    let ch0_echo_frames = encode_structured_segmented_outbound(
        99,
        PBO_CHANNEL_CHALLENGE,
        1,
        echo_ch0.len() as u32,
        CompressionType::Raw,
        &echo_ch0,
    )
    .unwrap();
    let echo_step = verifier.on_inbound_frame(&ch0_echo_frames[0], 10_010);
    assert!(!verifier.is_terminal());
    assert!(echo_step.verdict.is_none());

    // Mismatched transfer_id when enforce_transfer_id=true fails closed with 0x86.
    let mut bad_tid = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig {
            enforce_transfer_id: true,
            ..PboSessionVerifierConfig::default()
        },
    )
    .unwrap();
    bad_tid.start(7, 10_000).unwrap();
    let empty_manifest = PboManifestMessage {
        entries: Vec::new(),
        gproj_hash: Some(expected_gproj),
    }
    .encode()
    .unwrap();
    let wrong_tid_frames = encode_structured_segmented_outbound(
        expected_transfer_id + 99,
        PBO_CHANNEL_MANIFEST,
        0,
        empty_manifest.len() as u32,
        CompressionType::Raw,
        &empty_manifest,
    )
    .unwrap();
    let wrong_tid_step = bad_tid.on_inbound_frame(&wrong_tid_frames[0], 10_020);
    assert!(matches!(
        wrong_tid_step.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_PROTOCOL_VIOLATION,
            ..
        })
    ));

    // Clean Phase B pass (count == 0, matching transfer_id & gproj_hash) approves with NO Ch2 frames!
    let pass_frames = encode_structured_segmented_outbound(
        expected_transfer_id,
        PBO_CHANNEL_MANIFEST,
        0,
        empty_manifest.len() as u32,
        CompressionType::Raw,
        &empty_manifest,
    )
    .unwrap();
    let pass_step = verifier.on_inbound_frame(&pass_frames[0], 10_030);
    assert!(verifier.is_approved());
    assert_eq!(
        pass_step.verdict,
        Some(PboSessionVerdict::Approved { verified_count: 1 })
    );
    assert!(
        pass_step.outbound_frames.is_empty(),
        "Approved verdict must never emit Channel 2 frames"
    );

    // Inbound Channel 2 failure from client maps inverted word via 0x1408BEB78 cleanly.
    let mut cli_fail = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    cli_fail.start(7, 11_000).unwrap();
    let fail_verdict_payload = PboVerdictMessage {
        values: vec![1],
        gproj_hash: expected_gproj,
        detail: b"client detected pbo mismatch".to_vec(),
    }
    .encode()
    .unwrap();
    let ch2_user_arg = !((8u32 << 16) | 1u32); // word 8 -> 0x7C (PBO_REJECT_GPROJ_MISMATCH)
    let fail_ch2_frames = encode_structured_segmented_outbound(
        50,
        PBO_CHANNEL_VERDICT,
        ch2_user_arg,
        fail_verdict_payload.len() as u32,
        CompressionType::Raw,
        &fail_verdict_payload,
    )
    .unwrap();
    let fail_step = cli_fail.on_inbound_frame(&fail_ch2_frames[0], 11_010);
    assert!(matches!(
        fail_step.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_GPROJ_MISMATCH,
            ..
        })
    ));
}

#[test]
#[ignore = "requires local DayZServer with @CF/@VPPAdminTools/@BadlandsND/@MohawkValley under C:\\Program Files (x86)\\Steam\\steamapps\\common\\DayZServer"]
fn local_installed_mods_cf_vpp_badlands_mohawk_verify() {
    let root = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer");
    let mods = [
        PathBuf::from("@CF"),
        PathBuf::from("@VPPAdminTools"),
        PathBuf::from("@BadlandsND"),
        PathBuf::from("@MohawkValley"),
    ];
    let scan = PboCatalog::scan_server_root_with_mods(&root, &mods, &[], true).unwrap();

    // Expect 160 stock banks + all PBOs from @CF (3), @VPPAdminTools (3), @BadlandsND (4), @MohawkValley (4).
    assert_eq!(scan.catalog.len(), 174);
    assert_eq!(scan.mods_loaded.len(), 4);

    let cf = &scan.mods_loaded[0];
    assert_eq!(cf.name, "@CF");
    assert_eq!(cf.published_id, Some(1_559_212_036));
    assert_eq!(cf.pbo_count, 3);
    assert!(!cf.cfg_patches_addons.is_empty());

    let vpp = &scan.mods_loaded[1];
    assert_eq!(vpp.name, "@VPPAdminTools");
    assert_eq!(vpp.published_id, Some(1_828_439_124));
    assert_eq!(vpp.pbo_count, 3);
    assert!(!vpp.cfg_patches_addons.is_empty());

    let badlands = &scan.mods_loaded[2];
    assert_eq!(badlands.name, "@BadlandsND");
    assert_eq!(badlands.published_id, None);
    assert_eq!(badlands.pbo_count, 4);
    assert!(!badlands.cfg_patches_addons.is_empty());
    assert!(badlands
        .wrp_paths
        .iter()
        .any(|w| w.eq_ignore_ascii_case("badlandsnd\\world\\badlandsnd.wrp")));

    let mohawk = &scan.mods_loaded[3];
    assert_eq!(mohawk.name, "@MohawkValley");
    assert_eq!(mohawk.published_id, None);
    assert_eq!(mohawk.pbo_count, 4);
    assert!(!mohawk.cfg_patches_addons.is_empty());
    assert!(mohawk
        .wrp_paths
        .iter()
        .any(|w| w.eq_ignore_ascii_case("mohawkvalley\\world\\mohawkvalley.wrp")));

    // Verify EVERY mod PBO's .bisign RSA1 signature against keys (DayZServer\keys + <mod>\keys) + hash3!
    let mut mod_pbos_checked = 0usize;
    let mut phase_b_entries = Vec::new();
    for entry in scan.catalog.entries() {
        let rel_lower = entry.relative_path.to_ascii_lowercase();
        let is_mod = rel_lower.starts_with("@cf\\")
            || rel_lower.starts_with("@vppadmintools\\")
            || rel_lower.starts_with("@badlandsnd\\")
            || rel_lower.starts_with("@mohawkvalley\\");
        if is_mod {
            mod_pbos_checked += 1;
            assert!(
                entry.hash3.is_some(),
                "mod PBO missing hash3: {}",
                entry.relative_path
            );
            assert!(
                !entry.bisigns.is_empty(),
                "mod PBO missing .bisign: {}",
                entry.relative_path
            );
            let mut sig_verified = false;
            for sig in &entry.bisigns {
                if let Some(bikey) = scan.bikeys.get_by_sha256(&sig.bikey_sha256) {
                    assert!(
                        sig.verify_footer_sha1_with_bikey(bikey, &entry.footer_sha1),
                        "RSA1 footer verify failed for {} ({})",
                        entry.relative_path,
                        sig.file_name
                    );
                    if entry.file_size <= 64 * 1024 * 1024 {
                        let pbo_path = scan.catalog.source_path(&entry.relative_path).unwrap();
                        let mut f = fs::File::open(pbo_path).unwrap();
                        sig.verify_pbo_reader(bikey, &mut f).unwrap_or_else(|e| {
                            panic!(
                                "full RSA1 verify_pbo_reader failed for {}: {e}",
                                entry.relative_path
                            )
                        });
                    }
                    sig_verified = true;
                }
            }
            assert!(
                sig_verified,
                "no trusted bikey matched .bisign for {}",
                entry.relative_path
            );
            phase_b_entries.push(PboManifestEntry {
                entry_id: 0,
                name: entry.bank_prefix.as_bytes().to_vec(),
                path: b"modded".to_vec(),
                signature: entry.hash3.unwrap().to_vec(),
                hash: entry.relative_path.as_bytes().to_vec(),
            });
        }
    }
    assert_eq!(mod_pbos_checked, 14);

    let mut verifier = PboSessionVerifier::from_server_root_with_mods(
        &root,
        &mods,
        &[],
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    let start_step = verifier.start(1, 1_000).unwrap();
    let mut rx = SegmentedDataReceiver::new();
    let mut completed = Vec::new();
    for frame in &start_step.outbound_frames {
        let s = StructuredPboMessage::decode(frame).unwrap();
        let w = s.to_segmented_wire_message().unwrap().unwrap();
        if let Some(done) = rx.feed(w).unwrap() {
            completed.push(done);
        }
    }
    assert_eq!(completed.len(), 2);
    let phase_a = PboChallengeModsMessage::decode(&completed[1].payload).unwrap();
    assert_eq!(phase_a.gproj_hash, 0xFCE1_BC6E);
    assert_eq!(phase_a.mods.len(), 4);
    assert!(phase_a.mods.iter().any(|b| b.mod_id == -1 && b.pbo_hashes.len() == 160));
    assert!(phase_a.mods.iter().any(|b| b.mod_id == 0 && b.pbo_hashes.len() == 8));
    assert!(phase_a.mods.iter().any(|b| b.mod_id == 1_559_212_036 && b.pbo_hashes.len() == 3));
    assert!(phase_a.mods.iter().any(|b| b.mod_id == 1_828_439_124 && b.pbo_hashes.len() == 3));

    let outcome = verifier.engine().evaluate_phase_b_manifest(&PboManifestMessage {
        entries: phase_b_entries,
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(outcome.approved, "modded Phase B rejected: {}", outcome.detail);
}

#[test]
fn session_verifier_handles_virtual_path_file_ask_level0_retail_suffix_and_mismatch() {
    let root = TempRoot::new("virtual_path_level0");
    fs::create_dir_all(root.path.join("dta")).unwrap();
    fs::create_dir_all(root.path.join("addons")).unwrap();
    fs::create_dir_all(root.path.join("keys")).unwrap();

    let mut scripts_bytes = Vec::new();
    scripts_bytes.push(0);
    scripts_bytes.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    scripts_bytes.extend_from_slice(&[0u8; 16]);
    scripts_bytes.extend_from_slice(b"prefix\0scripts\0\0");
    scripts_bytes.extend_from_slice(b"config.cpp\0");
    for field in [0u32, 0, 0, 0, 7] {
        scripts_bytes.extend_from_slice(&field.to_le_bytes());
    }
    scripts_bytes.extend_from_slice(&[0u8; 21]);
    scripts_bytes.extend_from_slice(b"class A");
    let trailer_sha: [u8; 20] = Sha1::digest(&scripts_bytes).into();
    scripts_bytes.push(0);
    scripts_bytes.extend_from_slice(&trailer_sha);

    let bikey = make_bikey_bytes("dayz", 0x33);
    let bisign = make_bisign_bytes("dayz", 0x33, 3, 0x77);
    fs::write(root.path.join("dta").join("scripts.pbo"), &scripts_bytes).unwrap();
    fs::write(root.path.join("dta").join("scripts.pbo.dayz.bisign"), &bisign).unwrap();
    fs::write(root.path.join("keys").join("dayz.bikey"), &bikey).unwrap();

    let cfg = PboSessionVerifierConfig {
        require_client_gproj_hash: false,
        verify_rsa_signatures: false,
        ..PboSessionVerifierConfig::default()
    };
    let mut verifier = PboSessionVerifier::from_server_root(&root.path, cfg.clone()).unwrap();
    let ch0 = verifier.engine().build_challenge().unwrap();
    assert_eq!(ch0.entries.len(), 1);
    assert_eq!(ch0.entries[0].name, b"dayz");
    assert_eq!(
        ch0.entries[0].hash,
        BikeyMetadata::parse(&bikey).unwrap().key_blob(),
        "Channel 0 must carry the 148B Win32 PUBLICKEYBLOB, not the .bikey container"
    );
    assert_eq!(ch0.entries[0].hash.len(), 148);
    assert_eq!(&ch0.entries[0].hash[8..12], b"RSA1");
    verifier.start(1, 1_000).unwrap();

    // Asking by virtual path `"scripts\\config.cpp"` with level=0 succeeds.
    let ask_step = verifier
        .issue_file_signature_ask("scripts\\config.cpp", 0, 1_100)
        .unwrap();
    assert_eq!(
        StructuredPboMessage::decode(&ask_step.outbound_frames[0]).unwrap(),
        StructuredPboMessage::FileSignatureAsk(FileSignatureAskMessage {
            file: "scripts\\config.cpp".to_owned(),
            level: 0,
        })
    );

    let mut retail_data_to_hash = Vec::with_capacity(48);
    retail_data_to_hash.extend_from_slice(&trailer_sha);
    retail_data_to_hash.extend_from_slice(&[0x5Au8; 20]); // file_list_hash
    retail_data_to_hash.extend_from_slice(b"scripts\\");

    let answer_88 = FileSignatureAnswerMessage {
        file_name: "scripts\\config.cpp".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: bikey.clone(),
        signature: bisign[bisign.len() - 260..bisign.len() - 132].to_vec(), // raw sig2
        data_to_hash: retail_data_to_hash.clone(),
        version: 3,
        level: 0,
        index: 0,
    }
    .encode()
    .unwrap();
    let ok_step = verifier.on_inbound_frame(&answer_88, 1_200);
    assert!(verifier.is_approved(), "level=0 scripts\\config.cpp rejected: {:?}", ok_step.verdict);

    // 1-bit flip in footer hash1 must fail closed even when suffix_opt is present at level=0.
    let mut bad_verifier = PboSessionVerifier::from_server_root(&root.path, cfg).unwrap();
    bad_verifier.start(2, 2_000).unwrap();
    bad_verifier
        .issue_file_signature_ask("scripts\\config.cpp", 0, 2_100)
        .unwrap();
    let mut tampered_hash = retail_data_to_hash;
    tampered_hash[0] ^= 0x01;
    let bad_88 = FileSignatureAnswerMessage {
        file_name: "scripts\\config.cpp".to_owned(),
        key_name: "dayz".to_owned(),
        key_content: bikey,
        signature: bisign[bisign.len() - 260..bisign.len() - 132].to_vec(),
        data_to_hash: tampered_hash,
        version: 3,
        level: 0,
        index: 0,
    }
    .encode()
    .unwrap();
    let bad_step = bad_verifier.on_inbound_frame(&bad_88, 2_200);
    assert!(matches!(
        bad_step.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_HASH_MISMATCH,
            ..
        })
    ));
}
