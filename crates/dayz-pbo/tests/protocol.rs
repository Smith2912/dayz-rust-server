use dayz_pbo::*;
use sha1::{Digest, Sha1};
use std::{
    fs,
    io::Cursor,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("dayz_pbo_test_{label}_{pid}_{nanos}"));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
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

fn make_rsa1_key_blob(seed: u8) -> Vec<u8> {
    let mut blob = Vec::with_capacity(148);
    blob.extend_from_slice(&0x0000_0006u32.to_le_bytes()); // PUBLICKEYBLOB
    blob.extend_from_slice(&0x0000_2400u32.to_le_bytes()); // CALG_RSA_SIGN
    blob.extend_from_slice(b"RSA1");
    blob.extend_from_slice(&1024u32.to_le_bytes()); // 1024-bit
    blob.extend_from_slice(&65537u32.to_le_bytes());
    blob.extend(std::iter::repeat_n(seed, 128));
    assert_eq!(blob.len(), 148);
    blob
}

fn make_bikey_bytes(key_name: &str, seed: u8) -> Vec<u8> {
    let blob = make_rsa1_key_blob(seed);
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

#[test]
fn bikey_and_bisign_parsing_matches_header_hash_and_rejects_malformed() {
    let bikey_bytes = make_bikey_bytes("dayz", 0x11);
    let bikey = BikeyMetadata::parse(&bikey_bytes).unwrap();
    assert_eq!(bikey.key_name, "dayz");
    assert_eq!(bikey.key_bit_length, Some(1024));
    assert_eq!(bikey.raw_len, 157);

    let bisign_v3 = make_bisign_bytes("dayz", 0x11, 3, 0xA0);
    let parsed_v3 = BisignMetadata::parse(&bisign_v3).unwrap();
    assert_eq!(parsed_v3.key_name, "dayz");
    assert_eq!(parsed_v3.version, 3);
    assert_eq!(parsed_v3.sig_lengths, [128, 128, 128]);
    assert_eq!(parsed_v3.raw_len(), 557);
    assert!(parsed_v3.matches_bikey(&bikey));
    assert!(!format!("{parsed_v3:?}").contains("raw_bytes"));

    let bisign_v2 = make_bisign_bytes("dayz", 0x11, 2, 0xB0);
    assert_eq!(BisignMetadata::parse(&bisign_v2).unwrap().version, 2);

    // Reject empty, unsupported version, trailing bytes, truncated, bad key name.
    assert_eq!(BisignMetadata::parse(&[]), Err(BisignError::EmptyInput));
    let bad_ver = make_bisign_bytes("dayz", 0x11, 1, 0xA0);
    assert_eq!(
        BisignMetadata::parse(&bad_ver),
        Err(BisignError::UnsupportedVersion(1))
    );
    let mut trailing = bisign_v3.clone();
    trailing.push(0);
    assert_eq!(
        BisignMetadata::parse(&trailing),
        Err(BisignError::TrailingBytes(1))
    );
    assert_eq!(
        BisignMetadata::parse(&bisign_v3[..bisign_v3.len() - 1]),
        Err(BisignError::Truncated)
    );
    let bad_name = make_bisign_bytes("../evil", 0x11, 3, 0xA0);
    assert_eq!(
        BisignMetadata::parse(&bad_name),
        Err(BisignError::InvalidKeyName)
    );
}

#[test]
fn bikey_allowlist_scans_directory_and_enforces_bounds() {
    let dir = TempDir::new("bikey_dir");
    fs::write(dir.path.join("alpha.bikey"), make_bikey_bytes("alpha", 1)).unwrap();
    fs::write(dir.path.join("beta.bikey"), make_bikey_bytes("beta", 2)).unwrap();
    fs::write(dir.path.join("ignore.txt"), b"not a bikey").unwrap();

    let allowlist = BikeyAllowlist::scan_directory(&dir.path, 4).unwrap();
    assert_eq!(allowlist.len(), 2);
    let alpha = allowlist.get_by_name("ALPHA").unwrap();
    let alpha_sig = BisignMetadata::parse(&make_bisign_bytes("alpha", 1, 3, 5)).unwrap();
    assert!(allowlist.contains_bisign(&alpha_sig));
    assert!(allowlist.contains_sha256(&alpha.raw_sha256));

    // Bound check rejects when max_keys exceeded.
    assert!(BikeyAllowlist::scan_directory(&dir.path, 1).is_err());
}

#[test]
fn catalog_scanner_extracts_footer_sha1_and_matches_bisigns_deterministically() {
    let root = TempDir::new("catalog_scan");
    let dta = root.path.join("dta");
    let addons = root.path.join("addons");
    fs::create_dir_all(&dta).unwrap();
    fs::create_dir_all(&addons).unwrap();

    let bin_bytes = make_pbo_bytes(&[("config.bin", b"dayz-bin")]);
    let scripts_bytes = make_pbo_bytes(&[("init.c", b"void main() {}")]);
    let ai_bytes = make_pbo_bytes(&[("ai.c", b"ai-data")]);

    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let scripts_sha = extract_pbo_footer_sha1_from_bytes("scripts.pbo", &scripts_bytes).unwrap();
    let ai_sha = extract_pbo_footer_sha1_from_bytes("ai.pbo", &ai_bytes).unwrap();

    fs::write(dta.join("scripts.pbo"), &scripts_bytes).unwrap();
    fs::write(
        dta.join("scripts.pbo.dayz.bisign"),
        make_bisign_bytes("dayz", 0x11, 3, 0x20),
    )
    .unwrap();
    fs::write(dta.join("bin.pbo"), &bin_bytes).unwrap();
    fs::write(
        dta.join("bin.pbo.dayz.bisign"),
        make_bisign_bytes("dayz", 0x11, 3, 0x10),
    )
    .unwrap();
    fs::write(addons.join("ai.pbo"), &ai_bytes).unwrap();
    fs::write(
        addons.join("ai.pbo.dayz.bisign"),
        make_bisign_bytes("dayz", 0x11, 3, 0x30),
    )
    .unwrap();
    fs::write(
        addons.join("ai.pbo.modkey.bisign"),
        make_bisign_bytes("modkey", 0x22, 3, 0x40),
    )
    .unwrap();

    let cfg = PboScanConfig {
        verify_full_sha1: true,
        ..PboScanConfig::default()
    };
    let catalog =
        PboCatalog::scan_named_directories([("dta", dta.as_path()), ("addons", addons.as_path())], &cfg)
            .unwrap();

    assert_eq!(catalog.len(), 3);
    // Sorted deterministically by canonical_name: ai.pbo, bin.pbo, scripts.pbo
    let names: Vec<_> = catalog.entries().iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["ai.pbo", "bin.pbo", "scripts.pbo"]);

    let ai = catalog.get_by_name("AI.PBO").unwrap();
    assert_eq!(ai.footer_sha1, ai_sha);
    assert!(ai.full_sha1_verified);
    assert_eq!(ai.bisigns.len(), 2);
    assert_eq!(ai.bisigns[0].key_name, "dayz");
    assert_eq!(ai.bisigns[1].key_name, "modkey");

    let bin = catalog.get_by_name("dta\\BIN.pbo").unwrap();
    assert_eq!(bin.footer_sha1, bin_sha);
    assert_eq!(catalog.get_by_name("scripts.pbo").unwrap().footer_sha1, scripts_sha);

    // Unsafe path queries must return None.
    assert!(catalog.get_by_name("../bin.pbo").is_none());
    assert!(catalog.get_by_name("").is_none());

    // Reader helper matches byte helper.
    let mut cursor = Cursor::new(&bin_bytes);
    assert_eq!(
        extract_pbo_footer_sha1_from_reader("bin.pbo", &mut cursor, bin_bytes.len() as u64)
            .unwrap(),
        bin_sha
    );
}

#[test]
fn catalog_scanner_rejects_corrupt_footers_bounds_and_mismatched_bisigns() {
    let dir = TempDir::new("catalog_errors");

    // 1. PBO < 21 bytes
    fs::write(dir.path.join("tiny.pbo"), b"too-short").unwrap();
    assert!(matches!(
        PboCatalog::scan_directory(&dir.path, &PboScanConfig::default()),
        Err(PboScanError::PboTooSmall { .. })
    ));
    fs::remove_file(dir.path.join("tiny.pbo")).unwrap();

    // 2. Non-zero trailer marker
    let mut bad_marker = make_pbo_bytes(&[("a.c", b"123")]);
    let marker_idx = bad_marker.len() - 21;
    bad_marker[marker_idx] = 0x01;
    fs::write(dir.path.join("bad_marker.pbo"), &bad_marker).unwrap();
    assert!(matches!(
        PboCatalog::scan_directory(&dir.path, &PboScanConfig::default()),
        Err(PboScanError::MissingTrailerMarker { marker: 0x01, .. })
    ));
    fs::remove_file(dir.path.join("bad_marker.pbo")).unwrap();

    // 3. Corrupt payload detected when verify_full_sha1 == true
    let mut corrupt = make_pbo_bytes(&[("a.c", b"payload")]);
    corrupt[0] ^= 0x01;
    fs::write(dir.path.join("corrupt.pbo"), &corrupt).unwrap();
    assert!(matches!(
        PboCatalog::scan_directory(
            &dir.path,
            &PboScanConfig {
                verify_full_sha1: true,
                ..PboScanConfig::default()
            }
        ),
        Err(PboScanError::FooterChecksumMismatch { .. })
    ));
    fs::remove_file(dir.path.join("corrupt.pbo")).unwrap();

    // 4. Bisign filename suffix != embedded header key_name
    fs::write(dir.path.join("good.pbo"), make_pbo_bytes(&[("a.c", b"ok")])).unwrap();
    fs::write(
        dir.path.join("good.pbo.claimed.bisign"),
        make_bisign_bytes("actual", 0x11, 3, 1),
    )
    .unwrap();
    assert!(matches!(
        PboCatalog::scan_directory(&dir.path, &PboScanConfig::default()),
        Err(PboScanError::BisignKeyNameMismatch { .. })
    ));

    // 5. Capacity limit
    assert!(matches!(
        PboCatalog::scan_directory(
            &dir.path,
            &PboScanConfig {
                max_entries: 0,
                require_filename_key_match: false,
                ..PboScanConfig::default()
            }
        ),
        Err(PboScanError::CatalogCapacityExceeded { max: 0 })
    ));
}

#[test]
fn segmented_wire_roundtrips_channels_0_1_2_and_enforces_462_byte_boundary() {
    // Channel 0 single packet (<= 462 B)
    let ch0 = PboChallengeMessage {
        entries: vec![PboChallengeEntry {
            name: b"bin.pbo".to_vec(),
            hash: vec![0xAB; 20],
        }],
    };
    let ch0_frames = ch0.encode_segmented_raw(77, 3).unwrap();
    assert_eq!(ch0_frames.len(), 1);
    let mut rx = SegmentedDataReceiver::new();
    let msg0 = SegmentedWireMessage::decode_payload(&ch0_frames[0]).unwrap();
    let done0 = rx.feed(msg0).unwrap().unwrap();
    assert_eq!(done0.channel_id, 0);
    assert_eq!(done0.user_arg, 3);
    assert_eq!(done0.pbo_channel, Some(PboChannelKind::Challenge));
    assert_eq!(PboChallengeMessage::decode(&done0.payload).unwrap(), ch0);

    // Channel 1 multi-segment (> 462 B)
    let ch1 = PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 99,
            name: b"scripts.pbo".to_vec(),
            path: b"dta\\scripts.pbo".to_vec(),
            signature: make_bisign_bytes("dayz", 0x11, 3, 0x22),
            hash: vec![0xCD; 20],
        }],
        gproj_hash: Some(0x1234_5678),
    };
    let ch1_frames = ch1.encode_segmented_raw(88, 0).unwrap();
    assert!(ch1_frames.len() >= 2);
    let mut completed1 = None;
    for frame in &ch1_frames {
        let m = SegmentedWireMessage::decode_payload(frame).unwrap();
        if let Some(done) = rx.feed(m).unwrap() {
            completed1 = Some(done);
        }
    }
    let done1 = completed1.unwrap();
    assert_eq!(
        done1.pbo_channel,
        Some(PboChannelKind::ManifestClientToServer)
    );
    assert_eq!(PboManifestMessage::decode(&done1.payload).unwrap(), ch1);

    // Server-to-client manifest (gproj_hash: None)
    let ch1_s2c = PboManifestMessage {
        entries: ch1.entries.clone(),
        gproj_hash: None,
    };
    let s2c_bytes = ch1_s2c.encode().unwrap();
    assert_eq!(
        classify_raw_pbo_payload(1, &s2c_bytes),
        Ok(Some(PboChannelKind::ManifestServerToClient))
    );

    // Channel 2 Verdict (`0x1408BAB20` layout: values, gproj_hash, detail)
    let ch2 = PboVerdictMessage {
        values: vec![10, 20],
        gproj_hash: 0xFCE1_BC6E,
        detail: b"ok".to_vec(),
    };
    let ch2_frames = ch2.encode_segmented_raw(99, !0u32).unwrap();
    assert_eq!(ch2_frames.len(), 1);
    let done2 = rx
        .feed(SegmentedWireMessage::decode_payload(&ch2_frames[0]).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(done2.pbo_channel, Some(PboChannelKind::Verdict));
    assert_eq!(PboVerdictMessage::decode(&done2.payload).unwrap(), ch2);

    // Exact 462-byte boundary vs 463-byte split
    assert_eq!(
        encode_segmented_outbound(1, 0, 0, 462, CompressionType::Raw, &[0x11; 462])
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        encode_segmented_outbound(1, 0, 0, 463, CompressionType::Raw, &[0x11; 463])
            .unwrap()
            .len(),
        3
    );

    // Reject invalid transfer_id, channel out of range, overlapping segments, incomplete end
    assert_eq!(
        encode_segmented_outbound(INVALID_TRANSFER_ID, 0, 0, 4, CompressionType::Raw, b"abcd"),
        Err(SegmentedDataError::InvalidTransferId)
    );
    assert_eq!(
        encode_segmented_outbound(1, 4, 0, 4, CompressionType::Raw, b"abcd"),
        Err(SegmentedDataError::ChannelOutOfRange)
    );
    let seg_frames =
        encode_segmented_outbound(10, 0, 0, 500, CompressionType::Zlib, &[0x33; 500]).unwrap();
    let seg0 = SegmentedWireMessage::decode_payload(&seg_frames[0]).unwrap();
    assert!(rx.feed(seg0).unwrap().is_none());
    assert_eq!(rx.feed(seg0), Err(SegmentedDataError::OverlappingSegment));
    let end = SegmentedWireMessage::decode_payload(&seg_frames[2]).unwrap();
    assert_eq!(rx.feed(end), Err(SegmentedDataError::IncompleteTransfer));
}

#[test]
fn protocol_engine_approves_valid_client_manifest_over_segmented_frames() {
    let bikey_bytes = make_bikey_bytes("dayz", 0x55);
    let bikey = BikeyMetadata::parse(&bikey_bytes).unwrap();
    let bin_bytes = make_pbo_bytes(&[("bin.c", b"bin-data")]);
    let scripts_bytes = make_pbo_bytes(&[("scripts.c", b"scripts-data")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let scripts_sha = extract_pbo_footer_sha1_from_bytes("scripts.pbo", &scripts_bytes).unwrap();
    let bin_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x10);
    let scripts_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x20);
    let bin_sig = BisignMetadata::parse(&bin_sig_bytes).unwrap();
    let scripts_sig = BisignMetadata::parse(&scripts_sig_bytes).unwrap();

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "bin.pbo",
                "dta\\bin.pbo",
                bin_bytes.len() as u64,
                bin_sha,
                vec![bin_sig],
            )
            .unwrap(),
        )
        .unwrap();
    catalog
        .insert(
            PboCatalogEntry::new(
                "scripts.pbo",
                "dta\\scripts.pbo",
                scripts_bytes.len() as u64,
                scripts_sha,
                vec![scripts_sig],
            )
            .unwrap(),
        )
        .unwrap();

    let mut allowed_bikeys = BikeyAllowlist::new();
    allowed_bikeys.insert(bikey);
    let policy = PboVerificationPolicy {
        signature_level: SignatureVerificationLevel::Strict,
        expected_gproj_hash: Some(0xDEAD_BEEF),
        require_server_bisign_match: true,
        verify_rsa_signatures: false,
        allowed_bikeys,
        ..PboVerificationPolicy::default()
    };
    let engine = PboVerificationEngine::new(catalog, policy);

    // 1. Server generates Channel 0 challenge frames (allowlisted `.bikey` keys per retail 0x1408BAA00).
    let challenge_frames = engine.encode_challenge_frames(1, 3).unwrap();
    let challenge_msg =
        PboChallengeMessage::decode(&challenge_frames[0][COMPRESSED_DATA_HEADER_LEN..]).unwrap();
    assert_eq!(challenge_msg.entries.len(), 1);
    assert_eq!(challenge_msg.entries[0].name, b"dayz");
    assert_eq!(
        challenge_msg.entries[0].hash,
        engine
            .policy()
            .allowed_bikeys
            .get_by_name("dayz")
            .unwrap()
            .key_blob()
    );

    // 2. Client responds on Channel 1 with matching hashes (including 40-char hex variant) & bisigns.
    let manifest = PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: deterministic_entry_id("bin.pbo"),
                name: b"BIN.PBO".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: bin_sig_bytes,
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: deterministic_entry_id("scripts.pbo"),
                name: b"scripts.pbo".to_vec(),
                path: b"dta\\scripts.pbo".to_vec(),
                signature: scripts_sig_bytes,
                hash: encode_sha1_hex(&scripts_sha).into_bytes(),
            },
        ],
        gproj_hash: Some(0xDEAD_BEEF),
    };
    let frames = manifest.encode_segmented_raw(2, 0).unwrap();
    let frame_refs: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();

    let outcome = engine.evaluate_manifest_frames(&frame_refs).unwrap();
    assert!(outcome.approved);
    assert_eq!(outcome.status, PboVerdictStatus::Approved);
    assert_eq!(outcome.verified_count, 2);
    assert!(outcome.mismatches.is_empty());

    // 3. Build Channel 2 Verdict frames and roundtrip decode.
    let verdict_frames = outcome.encode_verdict_frames(3, Some(0xDEAD_BEEF)).unwrap();
    let mut rx = SegmentedDataReceiver::new();
    let done = rx
        .feed(SegmentedWireMessage::decode_payload(&verdict_frames[0]).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(done.pbo_channel, Some(PboChannelKind::Verdict));
    let decoded_verdict = PboVerdictMessage::decode(&done.payload).unwrap();
    assert_eq!(decoded_verdict.values, vec![2]);
    assert_eq!(decoded_verdict.detail, b"ok");
    assert_eq!(decoded_verdict.gproj_hash, 0xDEAD_BEEF);
}

#[test]
fn protocol_engine_fail_closed_on_missing_tampered_untrusted_duplicate_and_extra_pbos() {
    let bikey_dayz = BikeyMetadata::parse(&make_bikey_bytes("dayz", 0x55)).unwrap();
    let bikey_evil = BikeyMetadata::parse(&make_bikey_bytes("evil", 0x99)).unwrap();
    let bin_bytes = make_pbo_bytes(&[("bin.c", b"bin-data")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let bin_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x10);
    let bin_sig = BisignMetadata::parse(&bin_sig_bytes).unwrap();

    let extra_sha = [0xEEu8; 20];
    let extra_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x44);

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "bin.pbo",
                "dta\\bin.pbo",
                bin_bytes.len() as u64,
                bin_sha,
                vec![bin_sig],
            )
            .unwrap(),
        )
        .unwrap();

    let mut allowed_bikeys = BikeyAllowlist::new();
    allowed_bikeys.insert(bikey_dayz);
    let policy = PboVerificationPolicy {
        signature_level: SignatureVerificationLevel::Strict,
        expected_gproj_hash: Some(0x1111_2222),
        verify_rsa_signatures: false,
        allowed_bikeys,
        allowed_extra_pbos: vec![AllowedPboSpec::new("optional.pbo", vec![extra_sha])],
        ..PboVerificationPolicy::default()
    };
    let engine = PboVerificationEngine::new(catalog, policy);

    // 1. Missing required PBO
    let missing_manifest = PboManifestMessage {
        entries: vec![],
        gproj_hash: Some(0x1111_2222),
    };
    let missing_out = engine.evaluate_manifest(&missing_manifest);
    assert!(!missing_out.approved);
    assert_eq!(missing_out.status, PboVerdictStatus::MissingRequiredPbo);
    assert_eq!(missing_out.missing_count, 1);
    let s2c_frames = missing_out.encode_server_manifest_frames(10).unwrap();
    let mut rx = SegmentedDataReceiver::new();
    let s2c_done = rx
        .feed(SegmentedWireMessage::decode_payload(&s2c_frames[0]).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        s2c_done.pbo_channel,
        Some(PboChannelKind::ManifestServerToClient)
    );

    // 2. Hash mismatch
    let mut bad_sha = bin_sha;
    bad_sha[0] ^= 0xFF;
    let hash_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: bin_sig_bytes.clone(),
            hash: bad_sha.to_vec(),
        }],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(!hash_out.approved);
    assert_eq!(hash_out.status, PboVerdictStatus::HashMismatch);

    // 3. Untrusted bikey signature
    let evil_sig = make_bisign_bytes("evil", 0x99, 3, 0x77);
    assert_eq!(
        BisignMetadata::parse(&evil_sig).unwrap().bikey_sha256,
        bikey_evil.raw_sha256
    );
    let untrusted_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: evil_sig,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(!untrusted_out.approved);
    assert_eq!(
        untrusted_out.status,
        PboVerdictStatus::SignatureInvalidOrUntrusted
    );
    assert_eq!(
        untrusted_out.mismatches[0].kind,
        PboMismatchKind::UntrustedBikey
    );

    // 4. Unauthorized extra PBO
    let unauth_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"bin.pbo".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: bin_sig_bytes.clone(),
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"cheat.pbo".to_vec(),
                path: b"addons\\cheat.pbo".to_vec(),
                signature: extra_sig_bytes.clone(),
                hash: vec![0xAA; 20],
            },
        ],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(!unauth_out.approved);
    assert_eq!(unauth_out.status, PboVerdictStatus::UnauthorizedExtraPbo);

    // 5. Explicitly allowlisted extra PBO passes when validly signed & hashed!
    let allowed_extra_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"bin.pbo".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: bin_sig_bytes.clone(),
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"optional.pbo".to_vec(),
                path: b"addons\\optional.pbo".to_vec(),
                signature: extra_sig_bytes,
                hash: extra_sha.to_vec(),
            },
        ],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(allowed_extra_out.approved);
    assert_eq!(allowed_extra_out.verified_count, 2);

    // 6. Duplicate client entry rejected fail-closed
    let dup_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"bin.pbo".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: bin_sig_bytes.clone(),
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"BIN.pbo".to_vec(),
                path: b"dta\\BIN.pbo".to_vec(),
                signature: bin_sig_bytes.clone(),
                hash: vec![0xFF; 20],
            },
        ],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(!dup_out.approved);
    assert_eq!(dup_out.status, PboVerdictStatus::DuplicateClientEntry);

    // 7. Wrong gproj_hash rejected fail-closed
    let gproj_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: bin_sig_bytes,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0x9999_9999),
    });
    assert!(!gproj_out.approved);
    assert_eq!(gproj_out.status, PboVerdictStatus::GprojHashMismatch);

    // 8. Traversal in entry name rejected fail-closed
    let traversal_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"../bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: vec![],
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0x1111_2222),
    });
    assert!(!traversal_out.approved);
    assert_eq!(traversal_out.status, PboVerdictStatus::MalformedManifest);
}

#[test]
fn protocol_engine_enforces_exact_server_bisign_and_version_when_configured() {
    let bin_bytes = make_pbo_bytes(&[("bin.c", b"bin-data")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let server_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x10);
    let client_diff_sig = make_bisign_bytes("dayz", 0x55, 3, 0x20);
    let client_v2_sig = make_bisign_bytes("dayz", 0x55, 2, 0x10);
    let server_sig = BisignMetadata::parse(&server_sig_bytes).unwrap();

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "bin.pbo",
                "dta\\bin.pbo",
                bin_bytes.len() as u64,
                bin_sha,
                vec![server_sig],
            )
            .unwrap(),
        )
        .unwrap();

    // No separate bikey allowlist: Strict falls back to server catalog's exact bisign.
    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            min_bisign_version: 3,
            verify_rsa_signatures: false,
            ..PboVerificationPolicy::default()
        },
    );

    let diff_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: client_diff_sig,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(1),
    });
    assert!(!diff_out.approved);
    assert_eq!(
        diff_out.mismatches[0].kind,
        PboMismatchKind::SignatureBytesMismatch
    );

    let v2_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: client_v2_sig,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(1),
    });
    assert!(!v2_out.approved);
    assert_eq!(
        v2_out.mismatches[0].kind,
        PboMismatchKind::BisignVersionTooLow
    );

    let ok_out = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: server_sig_bytes,
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(1),
    });
    assert!(ok_out.approved);
}

#[test]
fn policy_levels_hash_only_allowlisted_bisign_extra_pbos_and_wire_parity() {
    let bikey = BikeyMetadata::parse(&make_bikey_bytes("dayz", 0x55)).unwrap();
    let bin_bytes = make_pbo_bytes(&[("bin.c", b"bin-data")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let sig_a = make_bisign_bytes("dayz", 0x55, 3, 0x10);
    let sig_b = make_bisign_bytes("dayz", 0x55, 3, 0x20);
    let server_sig = BisignMetadata::parse(&sig_a).unwrap();

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "bin.pbo",
                "dta\\bin.pbo",
                bin_bytes.len() as u64,
                bin_sha,
                vec![server_sig],
            )
            .unwrap(),
        )
        .unwrap();

    // HashOnly allows missing signature bytes when hash matches.
    let hash_only_engine = PboVerificationEngine::new(
        catalog.clone(),
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::HashOnly,
            ..PboVerificationPolicy::default()
        },
    );
    let hash_only_out = hash_only_engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 1,
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: Vec::new(),
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(42),
    });
    assert!(hash_only_out.approved);
    assert_eq!(hash_only_out.verdict_user_arg(), 0xFFFF_FFFF);

    // AllowlistedBisign + allow_extra_client_pbos accepts another valid sig from same trusted bikey,
    // but still rejects unsigned extra PBOs.
    let mut allowed_bikeys = BikeyAllowlist::new();
    allowed_bikeys.insert(bikey);
    let allowlist_engine = PboVerificationEngine::new(
        catalog.clone(),
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::AllowlistedBisign,
            allow_extra_client_pbos: true,
            verify_rsa_signatures: false,
            allowed_bikeys: allowed_bikeys.clone(),
            max_manifest_entries: 2,
            ..PboVerificationPolicy::default()
        },
    );
    let ok_allowlist = allowlist_engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"bin.pbo".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: sig_b.clone(),
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"client_opt.pbo".to_vec(),
                path: b"addons\\client_opt.pbo".to_vec(),
                signature: sig_b.clone(),
                hash: vec![0x44; 20],
            },
        ],
        gproj_hash: Some(42),
    });
    assert!(ok_allowlist.approved);
    assert_eq!(ok_allowlist.verified_count, 2);

    let unsigned_extra = allowlist_engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"bin.pbo".to_vec(),
                path: b"dta\\bin.pbo".to_vec(),
                signature: sig_b.clone(),
                hash: bin_sha.to_vec(),
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"unsigned.pbo".to_vec(),
                path: b"addons\\unsigned.pbo".to_vec(),
                signature: Vec::new(),
                hash: vec![0x44; 20],
            },
        ],
        gproj_hash: Some(42),
    });
    assert!(!unsigned_extra.approved);
    assert_eq!(
        unsigned_extra.status,
        PboVerdictStatus::SignatureInvalidOrUntrusted
    );

    // Exceeding max_manifest_entries fails closed.
    let over_cap = allowlist_engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![
            PboManifestEntry {
                entry_id: 1,
                name: b"a.pbo".to_vec(),
                path: Vec::new(),
                signature: Vec::new(),
                hash: vec![0; 20],
            },
            PboManifestEntry {
                entry_id: 2,
                name: b"b.pbo".to_vec(),
                path: Vec::new(),
                signature: Vec::new(),
                hash: vec![0; 20],
            },
            PboManifestEntry {
                entry_id: 3,
                name: b"c.pbo".to_vec(),
                path: Vec::new(),
                signature: Vec::new(),
                hash: vec![0; 20],
            },
        ],
        gproj_hash: Some(42),
    });
    assert!(!over_cap.approved);
    assert_eq!(over_cap.status, PboVerdictStatus::MalformedManifest);

    // Exact byte-for-byte wire parity with post_ccca_wire.rs Channel 0 vector:
    let mut expected_ch0 = Vec::new();
    expected_ch0.extend_from_slice(&1u32.to_le_bytes());
    expected_ch0.extend_from_slice(&7u32.to_le_bytes());
    expected_ch0.extend_from_slice(b"bin.pbo");
    expected_ch0.extend_from_slice(&4u32.to_le_bytes());
    expected_ch0.extend_from_slice(&[1, 2, 3, 4]);
    let ch0_msg = PboChallengeMessage {
        entries: vec![PboChallengeEntry {
            name: b"bin.pbo".to_vec(),
            hash: vec![1, 2, 3, 4],
        }],
    };
    assert_eq!(ch0_msg.encode().unwrap(), expected_ch0);
    let ch0_frames = ch0_msg.encode_segmented_raw(77, 42).unwrap();
    assert_eq!(ch0_frames.len(), 1);
    assert_eq!(&ch0_frames[0][0..4], &MAGIC_COMPRESSED_DATA.to_le_bytes());
    assert_eq!(&ch0_frames[0][4..8], &77u32.to_le_bytes());
    assert_eq!(&ch0_frames[0][8..12], &0u32.to_le_bytes());
    assert_eq!(&ch0_frames[0][12..16], &42u32.to_le_bytes());
    assert_eq!(
        &ch0_frames[0][COMPRESSED_DATA_HEADER_LEN..],
        expected_ch0.as_slice()
    );

    // Reject wrong channel or compressed payload on evaluate_manifest_frames.
    let wrong_chan = encode_segmented_outbound(5, 0, 0, expected_ch0.len() as u32, CompressionType::Raw, &expected_ch0).unwrap();
    let wrong_refs: Vec<&[u8]> = wrong_chan.iter().map(Vec::as_slice).collect();
    assert_eq!(
        allowlist_engine.evaluate_manifest_frames(&wrong_refs),
        Err(SegmentedDataError::ChannelOutOfRange)
    );
}

#[test]
fn structured_enfusion_codecs_eid_74_to_88_roundtrip_and_reject_malformed() {
    // Varint32 & ZigZag exact `.423` boundary checks
    assert_eq!(zigzag_encode_i32(0), 0);
    assert_eq!(zigzag_encode_i32(-1), 1);
    assert_eq!(zigzag_encode_i32(1), 2);
    assert_eq!(zigzag_encode_i32(-2), 3);
    assert_eq!(zigzag_decode_i32(zigzag_encode_i32(i32::MIN)), i32::MIN);
    assert_eq!(zigzag_decode_i32(zigzag_encode_i32(i32::MAX)), i32::MAX);

    let messages = vec![
        StructuredPboMessage::CompressedDataSegment(CompressedDataSegmentMessage {
            id: 77,
            channel_type: 1,
            data: vec![0xAA; 12],
            offset: 462,
            tot_size: 900,
        }),
        StructuredPboMessage::CompressedDataEnd(CompressedDataEndMessage {
            id: 77,
            channel_type: 1,
            count: 3,
            tot_size: 900,
            data_size_decompressed: 1200,
            compression: 3,
        }),
        StructuredPboMessage::CompressedData(CompressedDataMessage {
            id: 88,
            channel_type: 0,
            count: 5,
            data: vec![0xBB; 32],
            data_size_decompressed: 32,
            compression: 0,
        }),
        StructuredPboMessage::DataSignatureAsk(DataSignatureAskMessage {
            index: -3,
            level: 2,
        }),
        StructuredPboMessage::DataSignatureAnswer(DataSignatureAnswerMessage {
            index: -3,
            filename: "bin.pbo".to_owned(),
            key_name: "dayz".to_owned(),
            key_content: make_bikey_bytes("dayz", 0x11),
            signature: make_bisign_bytes("dayz", 0x11, 3, 0x22),
            hash: vec![0x33; 20],
            version: 3,
            level: 2,
        }),
        StructuredPboMessage::HackedData(HackedDataMessage {
            hack_type: 4,
            filename: "addons\\cheat.pbo".to_owned(),
        }),
        StructuredPboMessage::FileSignatureAsk(FileSignatureAskMessage {
            file: "dta\\bin.pbo".to_owned(),
            level: 2,
        }),
        StructuredPboMessage::FileSignatureAnswer(FileSignatureAnswerMessage {
            file_name: "dta\\bin.pbo".to_owned(),
            key_name: "dayz".to_owned(),
            key_content: make_bikey_bytes("dayz", 0x11),
            signature: vec![0x99; 128],
            data_to_hash: vec![0x44; 20],
            version: 3,
            level: 2,
            index: -1,
        }),
    ];

    for msg in &messages {
        let encoded = msg.encode().unwrap();
        let decoded = StructuredPboMessage::decode(&encoded).unwrap();
        assert_eq!(&decoded, msg);

        // Trailing byte must be rejected.
        let mut with_trailing = encoded.clone();
        with_trailing.push(0);
        assert_eq!(
            StructuredPboMessage::decode(&with_trailing),
            Err(StructuredWireError::TrailingBytes(1))
        );

        // Truncated payload must be rejected.
        if !encoded.is_empty() {
            assert_eq!(
                StructuredPboMessage::decode(&encoded[..encoded.len() - 1]),
                Err(StructuredWireError::Truncated)
            );
        }
    }

    // Check exact varint eid prefixes & no optional bitmask on wire:
    let ask_bytes = DataSignatureAskMessage { index: 0, level: 2 }.encode().unwrap();
    assert_eq!(ask_bytes, [77, 0, 2]);
    let hacked_bytes = HackedDataMessage {
        hack_type: 1,
        filename: "x".to_owned(),
    }
    .encode()
    .unwrap();
    assert_eq!(hacked_bytes, [79, 1, b'x', 0]);

    // Reject interior NUL and unsupported eid.
    assert_eq!(
        HackedDataMessage {
            hack_type: 1,
            filename: "bad\0name".to_owned(),
        }
        .encode(),
        Err(StructuredWireError::InteriorNul)
    );
    assert_eq!(
        StructuredPboMessage::decode(&[2]),
        Err(StructuredWireError::UnsupportedEid(2))
    );
}

#[test]
fn structured_segmented_frames_and_signature_answers_evaluate_fail_closed() {
    let bikey_bytes = make_bikey_bytes("dayz", 0x55);
    let bikey = BikeyMetadata::parse(&bikey_bytes).unwrap();
    let bin_bytes = make_pbo_bytes(&[("bin.c", b"bin-data")]);
    let bin_sha = extract_pbo_footer_sha1_from_bytes("bin.pbo", &bin_bytes).unwrap();
    let bin_sig_bytes = make_bisign_bytes("dayz", 0x55, 3, 0x10);
    let bin_sig = BisignMetadata::parse(&bin_sig_bytes).unwrap();

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "bin.pbo",
                "dta\\bin.pbo",
                bin_bytes.len() as u64,
                bin_sha,
                vec![bin_sig],
            )
            .unwrap(),
        )
        .unwrap();

    let mut allowed_bikeys = BikeyAllowlist::new();
    allowed_bikeys.insert(bikey);
    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            expected_gproj_hash: Some(0xCAFE_BABE),
            verify_rsa_signatures: false,
            allowed_bikeys,
            ..PboVerificationPolicy::default()
        },
    );

    // 1. Structured Channel 0 Challenge (`eid=76`)
    let ch0_frames = engine.encode_challenge_structured_frames(11, 3).unwrap();
    assert_eq!(ch0_frames.len(), 1);
    assert!(matches!(
        StructuredPboMessage::decode(&ch0_frames[0]).unwrap(),
        StructuredPboMessage::CompressedData(CompressedDataMessage {
            id: 11,
            channel_type: 0,
            count: 1,
            ..
        })
    ));

    // 2. Structured Channel 1 Manifest (`eid=74` + `eid=75`, > 462 B due to 557B bisign)
    let manifest = PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("bin.pbo"),
            name: b"bin.pbo".to_vec(),
            path: b"dta\\bin.pbo".to_vec(),
            signature: bin_sig_bytes.clone(),
            hash: bin_sha.to_vec(),
        }],
        gproj_hash: Some(0xCAFE_BABE),
    };
    let manifest_payload = manifest.encode().unwrap();
    assert!(manifest_payload.len() > MAX_SEGMENT_PAYLOAD_LEN);
    let structured_frames = encode_structured_segmented_outbound(
        12,
        PBO_CHANNEL_MANIFEST,
        0,
        manifest_payload.len() as u32,
        CompressionType::Raw,
        &manifest_payload,
    )
    .unwrap();
    assert!(structured_frames.len() >= 3);
    assert_eq!(
        StructuredPboMessage::decode(&structured_frames[0]).unwrap().eid(),
        EID_COMPRESSED_DATA_SEGMENT
    );
    assert_eq!(
        StructuredPboMessage::decode(structured_frames.last().unwrap())
            .unwrap()
            .eid(),
        EID_COMPRESSED_DATA_END
    );
    let structured_refs: Vec<&[u8]> = structured_frames.iter().map(Vec::as_slice).collect();
    let ok_outcome = engine.evaluate_structured_frames(&structured_refs).unwrap();
    assert!(ok_outcome.approved);

    // Encode structured Channel 2 Verdict (`eid=76`)
    let verdict_frames = ok_outcome.encode_verdict_structured_frames(13, None).unwrap();
    assert_eq!(verdict_frames.len(), 1);
    assert_eq!(
        StructuredPboMessage::decode(&verdict_frames[0]).unwrap().eid(),
        EID_COMPRESSED_DATA
    );

    // 3. `evaluate_channel_payload` fails closed on non-manifest channel and corrupt bytes
    assert!(!engine.evaluate_channel_payload(0, &manifest_payload).approved);
    assert!(!engine.evaluate_channel_payload(1, &[1, 0, 0]).approved);
    assert!(engine.evaluate_channel_payload(1, &manifest_payload).approved);

    // 4. `DataSignatureAnswer` (`eid=78`) & `FileSignatureAnswer` (`eid=88`) & `HackedData` (`eid=79`)
    let data_ok = engine.evaluate_structured_message(&StructuredPboMessage::DataSignatureAnswer(
        DataSignatureAnswerMessage {
            index: 0,
            filename: "bin.pbo".to_owned(),
            key_name: "dayz".to_owned(),
            key_content: bikey_bytes.clone(),
            signature: bin_sig_bytes,
            hash: bin_sha.to_vec(),
            version: 3,
            level: 2,
        },
    ));
    assert!(data_ok.approved);

    // Separated key_content (raw RSA1 blob) + raw signature + hex hash on `eid=88`:
    let file_ok = engine.evaluate_structured_message(&StructuredPboMessage::FileSignatureAnswer(
        FileSignatureAnswerMessage {
            file_name: "dta\\bin.pbo".to_owned(),
            key_name: "dayz".to_owned(),
            key_content: make_rsa1_key_blob(0x55),
            signature: vec![0xAA; 128],
            data_to_hash: encode_sha1_hex(&bin_sha).into_bytes(),
            version: 3,
            level: 2,
            index: 0,
        },
    ));
    assert!(file_ok.approved);

    // Untrusted key on `eid=88` fails closed
    let file_untrusted =
        engine.evaluate_structured_message(&StructuredPboMessage::FileSignatureAnswer(
            FileSignatureAnswerMessage {
                file_name: "dta\\bin.pbo".to_owned(),
                key_name: "evil".to_owned(),
                key_content: make_rsa1_key_blob(0x99),
                signature: vec![0xAA; 128],
                data_to_hash: bin_sha.to_vec(),
                version: 3,
                level: 2,
                index: 0,
            },
        ));
    assert!(!file_untrusted.approved);
    assert_eq!(
        file_untrusted.status,
        PboVerdictStatus::SignatureInvalidOrUntrusted
    );

    // `HackedData` (`eid=79`) always fails closed
    let hacked_out = engine.evaluate_structured_message(&StructuredPboMessage::HackedData(
        HackedDataMessage {
            hack_type: 1,
            filename: "bin.pbo".to_owned(),
        },
    ));
    assert!(!hacked_out.approved);
    assert_eq!(
        hacked_out.status,
        PboVerdictStatus::SignatureInvalidOrUntrusted
    );
}

#[test]
fn scan_server_root_discovers_dta_addons_and_rejects_empty_root() {
    let root = TempDir::new("server_root");
    assert!(matches!(
        PboCatalog::scan_server_root(&root.path, &PboScanConfig::default()),
        Err(PboScanError::InvalidDirectory(_))
    ));

    fs::create_dir_all(root.path.join("dta")).unwrap();
    fs::create_dir_all(root.path.join("addons")).unwrap();
    fs::write(
        root.path.join("dta").join("bin.pbo"),
        make_pbo_bytes(&[("cfg.c", b"1")]),
    )
    .unwrap();
    fs::write(
        root.path.join("addons").join("ai.pbo"),
        make_pbo_bytes(&[("ai.c", b"2")]),
    )
    .unwrap();

    let catalog = PboCatalog::scan_server_root(&root.path, &PboScanConfig::default()).unwrap();
    assert_eq!(catalog.len(), 2);
    assert_eq!(catalog.get_by_name("bin.pbo").unwrap().relative_path, "dta\\bin.pbo");
    assert_eq!(catalog.get_by_name("ai.pbo").unwrap().relative_path, "addons\\ai.pbo");
}

#[test]
fn normalization_helpers_and_stored_member_preserve_ascii_case_and_utf8() {
    use std::cmp::Ordering;

    assert_eq!(dayz_pbo::normalize_pbo_name(r"AddOns\AI.PBO"), "addons/ai.pbo");
    assert!(dayz_pbo::eq_pbo_name(r"Dta\Scripts\Config.CPP", "dta/scripts/config.cpp"));
    assert!(!dayz_pbo::eq_pbo_name("café.pbo", "cafÉ.pbo"));
    assert_eq!(
        dayz_pbo::cmp_pbo_name(r"A\b.pbo", "a/c.pbo"),
        Ordering::Less
    );
    assert_eq!(
        dayz_pbo::cmp_pbo_name(r"AddOns\Test.pbo", "addons/test.pbo"),
        Ordering::Equal
    );

    let long_a = format!(r"{}\Sub\Item.PBO", "A".repeat(270));
    let long_b = format!("{}/sub/item.pbo", "a".repeat(270));
    assert!(dayz_pbo::eq_pbo_name(&long_a, &long_b));
    assert_eq!(dayz_pbo::normalize_pbo_name(&long_a), long_b);

    let root = TempDir::new("pbo_norm_lookup");
    let addons = root.path.join("addons");
    fs::create_dir_all(&addons).unwrap();
    let pbo_bytes = make_pbo_bytes(&[("cfg.c", b"1")]);
    fs::write(addons.join("Bin.pbo"), &pbo_bytes).unwrap();
    fs::write(addons.join("café.pbo"), &pbo_bytes).unwrap();

    let catalog = PboCatalog::scan_directory(&addons, &PboScanConfig::default()).unwrap();
    assert_eq!(
        catalog.get_by_name(r"AddOns\BIN.PBO").map(|e| e.canonical_name.as_str()),
        Some("bin.pbo")
    );
    assert_eq!(
        catalog.get_by_name("BIN.PBO").map(|e| e.canonical_name.as_str()),
        Some("bin.pbo")
    );
    assert_eq!(
        catalog.get_by_canonical_name("bin.pbo").map(|e| e.name.as_str()),
        Some("Bin.pbo")
    );
    assert!(catalog.get_by_name(&long_a).is_none());
    assert!(catalog.get_by_name("café.pbo").is_some());
    assert!(catalog.get_by_name("cafÉ.pbo").is_none());

    let member_bytes = b"class CfgPatches {};";
    let archive_bytes = make_pbo_bytes(&[(r"scripts\Init.c", member_bytes), ("café.txt", b"hi")]);

    let archive = dayz_pbo::Archive::parse(&archive_bytes).unwrap();
    assert_eq!(
        archive.stored_member(&archive_bytes, "SCRIPTS/init.c").unwrap(),
        member_bytes
    );
    assert_eq!(
        archive.stored_member(&archive_bytes, r"scripts\INIT.C").unwrap(),
        member_bytes
    );
    assert_eq!(
        archive.stored_member(&archive_bytes, "café.txt").unwrap(),
        b"hi"
    );
    assert!(archive.stored_member(&archive_bytes, "cafÉ.txt").is_err());
}

#[test]
fn parallel_and_sequential_directory_scans_match_entries_hashes_and_digest() {
    let root = TempDir::new("pbo_parallel_parity");
    let addons = root.path.join("addons");
    fs::create_dir_all(&addons).unwrap();

    // 14 PBOs (>= DEFAULT_PARALLEL_SCAN_THRESHOLD = 8), including > 64 KiB payloads
    // to exercise per-worker reusable 64 KiB I/O scratch + Sha1::reset across chunks.
    let specs = [
        ("Zebra_Mod.pbo", 75_000usize, vec![("dayz", 0x11, 3, 0xA0), ("ModKey", 0x22, 2, 0xB0)]),
        ("alpha.pbo", 1_024, vec![("dayz", 0x11, 3, 0xA1)]),
        ("Beta_Map.pbo", 132_000, vec![("dayz", 0x11, 3, 0xA2), ("alpha", 0x33, 3, 0xC2)]),
        ("charlie.pbo", 4_096, vec![]),
        ("Delta_Core.pbo", 65_537, vec![("dayz", 0x11, 3, 0xA3)]),
        ("echo.pbo", 512, vec![("dayz", 0x11, 2, 0xA4)]),
        ("Foxtrot.pbo", 70_000, vec![("ModKey", 0x22, 3, 0xB4)]),
        ("golf.pbo", 256, vec![("dayz", 0x11, 3, 0xA5)]),
        ("Hotel_UI.pbo", 9_000, vec![("dayz", 0x11, 3, 0xA6)]),
        ("india.pbo", 80_000, vec![("dayz", 0x11, 3, 0xA7)]),
        ("Juliet.pbo", 128, vec![]),
        ("Kilo_Assets.pbo", 68_000, vec![("dayz", 0x11, 3, 0xA8), ("alpha", 0x33, 3, 0xC8)]),
        ("lima.pbo", 3_333, vec![("dayz", 0x11, 3, 0xA9)]),
        ("Mike_Sound.pbo", 96_000, vec![("dayz", 0x11, 3, 0xAA)]),
    ];

    for (idx, (name, payload_len, bisigns)) in specs.iter().enumerate() {
        let mut payload = vec![0u8; *payload_len];
        for (off, byte) in payload.iter_mut().enumerate() {
            *byte = ((idx * 31 + off * 17) & 0xFF) as u8;
        }
        let pbo_bytes = make_pbo_bytes(&[("data.bin", &payload)]);
        fs::write(addons.join(name), &pbo_bytes).unwrap();
        for (key_name, seed, ver, sig_seed) in bisigns {
            let bisign_bytes = make_bisign_bytes(key_name, *seed, *ver, *sig_seed);
            fs::write(
                addons.join(format!("{name}.{key_name}.bisign")),
                bisign_bytes,
            )
            .unwrap();
        }
    }

    for verify_full_sha1 in [false, true] {
        let cfg = PboScanConfig {
            verify_full_sha1,
            ..PboScanConfig::default()
        };
        let seq = PboCatalog::scan_directory_sequential(&addons, &cfg).unwrap();
        let par = PboCatalog::scan_directory_parallel(&addons, &cfg).unwrap();
        let auto = PboCatalog::scan_directory(&addons, &cfg).unwrap();

        assert_eq!(seq.len(), specs.len());
        assert_eq!(seq.entries(), par.entries());
        assert_eq!(seq.entries(), auto.entries());
        assert_eq!(seq, par);
        assert_eq!(seq, auto);
        assert_eq!(seq.deterministic_digest(), par.deterministic_digest());
        assert_eq!(seq.deterministic_digest(), auto.deterministic_digest());

        for (name, _, _) in &specs {
            assert_eq!(seq.get_by_name(name), par.get_by_name(name));
            assert_eq!(seq.get_by_name(name), auto.get_by_name(name));
        }
    }

    // Also verify small directories (< DEFAULT_PARALLEL_SCAN_THRESHOLD) produce identical
    // results under scan_directory_parallel vs scan_directory_sequential.
    let small_dir = root.path.join("small");
    fs::create_dir_all(&small_dir).unwrap();
    for name in ["One.pbo", "two.pbo"] {
        fs::write(small_dir.join(name), make_pbo_bytes(&[("cfg.c", b"abc")])).unwrap();
        fs::write(
            small_dir.join(format!("{name}.dayz.bisign")),
            make_bisign_bytes("dayz", 0x11, 3, 0x55),
        )
        .unwrap();
    }
    let small_cfg = PboScanConfig {
        verify_full_sha1: true,
        ..PboScanConfig::default()
    };
    let small_seq = PboCatalog::scan_directory_sequential(&small_dir, &small_cfg).unwrap();
    let small_par = PboCatalog::scan_directory_parallel(&small_dir, &small_cfg).unwrap();
    let small_auto = PboCatalog::scan_directory(&small_dir, &small_cfg).unwrap();
    assert_eq!(small_seq, small_par);
    assert_eq!(small_seq, small_auto);
    assert_eq!(small_seq.deterministic_digest(), small_par.deterministic_digest());

    // Error parity: corrupt footer SHA-1 must fail identically under sequential and parallel scans.
    let mut corrupt = fs::read(addons.join("Delta_Core.pbo")).unwrap();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    fs::write(addons.join("Delta_Core.pbo"), corrupt).unwrap();
    let strict_cfg = PboScanConfig {
        verify_full_sha1: true,
        ..PboScanConfig::default()
    };
    assert_eq!(
        PboCatalog::scan_directory_sequential(&addons, &strict_cfg),
        PboCatalog::scan_directory_parallel(&addons, &strict_cfg)
    );
    assert!(matches!(
        PboCatalog::scan_directory(&addons, &strict_cfg),
        Err(PboScanError::FooterChecksumMismatch { .. })
    ));
}

#[test]
fn bounded_archive_and_catalog_member_extraction_handles_paths_and_fails_closed() {
    let config_bin = b"\x00raP\x00\x00\x00\x00class CfgPatches { class DemoMod {}; };";
    let mission_c = b"void main() { Print(\"DayZ\"); }\n";
    let pbo_prefix = b"DZ\\demo\\mod\n";
    let empty_marker = b"";

    let pbo_bytes = make_pbo_bytes(&[
        ("$PBOPREFIX$", pbo_prefix),
        (r"Scripts\Mission.c", mission_c),
        ("Config.bin", config_bin),
        ("empty.txt", empty_marker),
    ]);

    // 1. In-memory bounded extraction + header-only reader parity.
    let parsed = Archive::parse(&pbo_bytes).unwrap();
    let mut reader = Cursor::new(&pbo_bytes);
    let header_only = Archive::parse_header_from_reader(&mut reader).unwrap();
    assert_eq!(header_only.payload_end, parsed.payload_end);
    assert_eq!(header_only.entries.len(), parsed.entries.len());

    assert_eq!(
        parsed
            .extract_member_bytes(&pbo_bytes, "$pboprefix$", 64)
            .unwrap(),
        pbo_prefix
    );
    assert_eq!(
        parsed
            .extract_member_bytes(&pbo_bytes, "SCRIPTS/mission.c", mission_c.len())
            .unwrap(),
        mission_c
    );
    assert_eq!(
        header_only
            .extract_member_bytes_from_reader(&mut reader, r"config.BIN", config_bin.len())
            .unwrap(),
        config_bin
    );
    assert_eq!(
        header_only
            .extract_member_bytes_from_reader(&mut reader, "EMPTY.TXT", 0)
            .unwrap(),
        empty_marker
    );

    // Oversized, missing, truncated, compressed, and overflow boundary checks.
    assert!(
        parsed
            .extract_member_bytes(&pbo_bytes, "config.bin", config_bin.len() - 1)
            .is_err()
    );
    assert!(
        header_only
            .extract_member_bytes_from_reader(&mut reader, "scripts/mission.c", mission_c.len() - 1)
            .is_err()
    );
    assert!(
        parsed
            .extract_member_bytes(&pbo_bytes, "does_not_exist.c", 1024)
            .is_err()
    );

    let truncated_payload = &pbo_bytes[..parsed.payload_end - 4];
    let mut trunc_cursor = Cursor::new(truncated_payload);
    assert!(
        header_only
            .extract_member_bytes_from_reader(&mut trunc_cursor, "config.bin", 1024)
            .is_err()
    );

    let mut mutated = Archive::parse(&pbo_bytes).unwrap();
    mutated.entries[2].file_offset = usize::MAX - 2;
    assert!(
        mutated
            .extract_member_bytes(&pbo_bytes, "config.bin", 1024)
            .is_err()
    );
    mutated.entries[2].file_offset = 0;
    mutated.entries[2].stored_size = (mutated.payload_end + 1) as u32;
    assert!(
        mutated
            .extract_member_bytes(&pbo_bytes, "config.bin", usize::MAX)
            .is_err()
    );
    mutated.entries[2].method = 0x4370_7273; // compressed marker
    assert!(
        mutated
            .extract_member_bytes(&pbo_bytes, "config.bin", usize::MAX)
            .is_err()
    );

    // 2. Disk-backed catalog extraction through verified PBO boundaries.
    let root = TempDir::new("pbo_catalog_read_member");
    let addons = root.path.join("addons");
    fs::create_dir_all(&addons).unwrap();
    let mod_pbo_path = addons.join("Demo_Mod.pbo");
    fs::write(&mod_pbo_path, &pbo_bytes).unwrap();

    assert_eq!(
        header_only
            .extract_member_bytes_from_path(&mod_pbo_path, "config.bin", 1024)
            .unwrap(),
        config_bin
    );

    let catalog = PboCatalog::scan_server_root(&root.path, &PboScanConfig::default()).unwrap();
    assert_eq!(catalog.source_path("DEMO_MOD.PBO"), Some(mod_pbo_path.as_path()));
    assert_eq!(
        catalog
            .read_member_by_name("demo_mod.pbo", "$PBOPREFIX$", 128)
            .unwrap(),
        pbo_prefix
    );
    assert_eq!(
        catalog
            .read_member_by_name(r"AddOns\DEMO_MOD.PBO", "scripts/MISSION.C", mission_c.len())
            .unwrap(),
        mission_c
    );
    assert_eq!(
        catalog
            .read_member_by_name("demo_mod.pbo", "CONFIG.BIN", config_bin.len())
            .unwrap(),
        config_bin
    );

    assert!(matches!(
        catalog.read_member_by_name("unknown.pbo", "config.bin", 1024),
        Err(PboScanError::PboNotFound(_))
    ));
    assert!(matches!(
        catalog.read_member_by_name("demo_mod.pbo", "config.bin", config_bin.len() - 1),
        Err(PboScanError::MemberExtraction { .. })
    ));
    assert!(matches!(
        catalog.read_member_by_name("demo_mod.pbo", "missing.bin", 1024),
        Err(PboScanError::MemberExtraction { .. })
    ));

    let mut manual_only = PboCatalog::new();
    manual_only
        .insert(
            PboCatalogEntry::new("manual.pbo", "addons\\manual.pbo", 64, [0x11; 20], vec![])
                .unwrap(),
        )
        .unwrap();
    assert!(matches!(
        manual_only.read_member_by_name("manual.pbo", "config.bin", 1024),
        Err(PboScanError::MissingSourcePath(_))
    ));

    // Tamper footer SHA-1 on disk after catalog scan -> read_member_by_name must fail closed.
    let mut tampered = pbo_bytes.clone();
    let last_idx = tampered.len() - 1;
    tampered[last_idx] ^= 0x01;
    fs::write(&mod_pbo_path, &tampered).unwrap();
    assert!(matches!(
        catalog.read_member_by_name("demo_mod.pbo", "config.bin", 1024),
        Err(PboScanError::FooterChecksumMismatch { .. })
    ));
}

#[test]
fn scan_server_root_with_mods_loads_client_server_mods_keys_and_challenges() {
    let root = TempDir::new("pbo_with_mods");
    let base_addons = root.path.join("addons");
    let base_keys = root.path.join("keys");
    let client_mod = root.path.join("@CF");
    let client_mod_addons = client_mod.join("addons");
    let client_mod_keys = client_mod.join("Keys"); // test mixed case Keys dir
    let server_mod_root = TempDir::new("pbo_abs_server_mod");
    let server_mod = server_mod_root.path.join("@AdminServer");
    let server_mod_addons = server_mod.join("addons");

    for dir in [
        &base_addons,
        &base_keys,
        &client_mod_addons,
        &client_mod_keys,
        &server_mod_addons,
    ] {
        fs::create_dir_all(dir).unwrap();
    }

    fs::write(base_keys.join("dayz.bikey"), make_bikey_bytes("dayz", 0x11)).unwrap();
    fs::write(client_mod_keys.join("cf.bikey"), make_bikey_bytes("cf", 0x22)).unwrap();

    let base_pbo = make_pbo_bytes(&[("base.c", b"base")]);
    fs::write(base_addons.join("Base_Core.pbo"), &base_pbo).unwrap();
    fs::write(
        base_addons.join("Base_Core.pbo.dayz.bisign"),
        make_bisign_bytes("dayz", 0x11, 3, 0x30),
    )
    .unwrap();

    let mod_pbo = make_pbo_bytes(&[("config.bin", b"modcfg")]);
    fs::write(client_mod_addons.join("CF_Core.pbo"), &mod_pbo).unwrap();
    fs::write(
        client_mod_addons.join("CF_Core.pbo.cf.bisign"),
        make_bisign_bytes("cf", 0x22, 3, 0x40),
    )
    .unwrap();

    let srv_pbo = make_pbo_bytes(&[("server_only.c", b"secret_srv")]);
    fs::write(server_mod_addons.join("Admin_Tools.pbo"), &srv_pbo).unwrap();

    for parallel in [false, true] {
        let scan = PboCatalog::scan_server_root_with_mods(
            &root.path,
            &[PathBuf::from("@CF")],
            std::slice::from_ref(&server_mod),
            parallel,
        )
        .unwrap();

        assert_eq!(scan.catalog.len(), 3);
        assert_eq!(scan.bikeys.len(), 2);
        assert!(scan.bikeys.get_by_name("dayz").is_some());
        assert!(scan.bikeys.get_by_name("cf").is_some());
        assert_eq!(scan.mods_loaded.len(), 2);
        assert_eq!(scan.mods_loaded[0].name, "@CF");
        assert_eq!(scan.mods_loaded[0].kind, LoadedModKind::ClientMod);
        assert_eq!(scan.mods_loaded[0].pbo_count, 1);
        assert_eq!(scan.mods_loaded[0].bikey_count, 1);
        assert_eq!(scan.mods_loaded[1].name, "@AdminServer");
        assert_eq!(scan.mods_loaded[1].kind, LoadedModKind::ServerMod);
        assert_eq!(scan.mods_loaded[1].pbo_count, 1);
        assert_eq!(scan.mods_loaded[1].bikey_count, 0);
        assert!(scan.catalog.is_server_only("admin_tools.pbo"));
        assert!(!scan.catalog.is_server_only("cf_core.pbo"));

        // Server-only PBOs are readable via catalog boundary, but excluded from client challenge.
        assert_eq!(
            scan.catalog
                .read_member_by_name("admin_tools.pbo", "server_only.c", 64)
                .unwrap(),
            b"secret_srv"
        );
        assert_eq!(
            scan.catalog
                .read_member_by_name("cf_core.pbo", "config.bin", 64)
                .unwrap(),
            b"modcfg"
        );
        let challenge = scan.catalog.to_challenge_message().unwrap();
        assert_eq!(challenge.entries.len(), 2);

        let engine = PboVerificationEngine::new(
            scan.catalog.clone(),
            PboVerificationPolicy {
                signature_level: SignatureVerificationLevel::Strict,
                verify_rsa_signatures: false,
                allowed_bikeys: scan.bikeys.clone(),
                require_client_gproj_hash: false,
                ..PboVerificationPolicy::default()
            },
        );
        // Client manifest with base + -mod= (without -serverMod=) must pass strict evaluation.
        let base_entry = scan.catalog.get_by_canonical_name("base_core.pbo").unwrap();
        let mod_entry = scan.catalog.get_by_canonical_name("cf_core.pbo").unwrap();
        let outcome = engine.evaluate_manifest(&PboManifestMessage {
            entries: vec![
                PboManifestEntry {
                    entry_id: base_entry.entry_id,
                    name: base_entry.name.as_bytes().to_vec(),
                    path: base_entry.relative_path.as_bytes().to_vec(),
                    hash: base_entry.footer_sha1.to_vec(),
                    signature: base_entry.bisigns[0].raw_bytes().to_vec(),
                },
                PboManifestEntry {
                    entry_id: mod_entry.entry_id,
                    name: mod_entry.name.as_bytes().to_vec(),
                    path: mod_entry.relative_path.as_bytes().to_vec(),
                    hash: mod_entry.footer_sha1.to_vec(),
                    signature: mod_entry.bisigns[0].raw_bytes().to_vec(),
                },
            ],
            gproj_hash: None,
        });
        assert!(outcome.approved, "unexpected rejection: {}", outcome.detail);
        assert_eq!(outcome.verified_count, 2);
    }

    // Missing -mod= directory must fail closed.
    assert!(matches!(
        PboCatalog::scan_server_root_with_mods(
            &root.path,
            &[PathBuf::from("@DoesNotExist")],
            &[],
            false,
        ),
        Err(PboScanError::InvalidDirectory(_))
    ));
}

fn rsa_test_sign_1024(sha1: &[u8; 20]) -> ([u8; 128], Vec<u8>) {
    const N_LE: [u8; 128] = [
        45, 78, 77, 255, 150, 61, 38, 59, 106, 206, 148, 45, 147, 45, 198, 221, 123, 59, 88, 89,
        64, 134, 152, 242, 212, 6, 28, 169, 71, 30, 197, 174, 10, 20, 36, 113, 126, 58, 33, 221,
        209, 238, 134, 104, 228, 30, 169, 177, 243, 194, 3, 35, 34, 120, 237, 207, 205, 68, 193,
        114, 139, 3, 105, 101, 158, 116, 37, 128, 98, 146, 226, 110, 237, 17, 138, 4, 14, 195, 165,
        9, 13, 219, 161, 19, 82, 31, 39, 134, 165, 3, 13, 184, 136, 255, 27, 60, 182, 43, 23, 20,
        209, 141, 149, 208, 119, 37, 177, 224, 36, 194, 180, 211, 60, 77, 8, 38, 64, 205, 6, 251,
        192, 104, 97, 79, 4, 242, 17, 172,
    ];
    const D_LE: [u8; 128] = [
        1, 51, 88, 32, 89, 190, 12, 89, 248, 230, 71, 126, 88, 48, 41, 224, 33, 248, 64, 30, 169,
        154, 194, 36, 250, 192, 33, 77, 66, 63, 72, 128, 152, 137, 112, 52, 201, 146, 187, 30, 184,
        76, 60, 59, 37, 70, 94, 136, 68, 122, 134, 107, 49, 78, 200, 230, 122, 37, 96, 236, 60, 20,
        152, 224, 159, 79, 207, 229, 56, 206, 238, 46, 211, 171, 128, 191, 34, 188, 226, 243, 33,
        233, 23, 72, 18, 157, 27, 152, 30, 197, 15, 218, 188, 192, 6, 152, 202, 19, 175, 148, 41,
        58, 32, 203, 172, 39, 67, 121, 60, 200, 225, 24, 82, 94, 122, 228, 192, 164, 127, 101, 239,
        127, 0, 85, 171, 54, 90, 81,
    ];
    const DIGEST_INFO: [u8; 15] = [
        0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
    ];

    let mut em_be = [0xFFu8; 128];
    em_be[0] = 0x00;
    em_be[1] = 0x01;
    em_be[128 - 36] = 0x00;
    em_be[128 - 35..128 - 20].copy_from_slice(&DIGEST_INFO);
    em_be[128 - 20..].copy_from_slice(sha1);

    let to_limbs = |le: &[u8; 128]| -> [u32; 32] {
        let mut out = [0u32; 32];
        for (i, c) in le.chunks_exact(4).enumerate() {
            out[i] = u32::from_le_bytes(c.try_into().unwrap());
        }
        out
    };
    let cmp = |a: &[u32; 32], b: &[u32; 32]| -> std::cmp::Ordering {
        for i in (0..32).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        std::cmp::Ordering::Equal
    };
    let sub = |a: &mut [u32; 32], b: &[u32; 32]| {
        let mut borrow = 0u64;
        for i in 0..32 {
            let av = u64::from(a[i]);
            let bv = u64::from(b[i]) + borrow;
            if av >= bv {
                a[i] = (av - bv) as u32;
                borrow = 0;
            } else {
                a[i] = ((1u64 << 32) + av - bv) as u32;
                borrow = 1;
            }
        }
    };
    let mul_mod = |a: &[u32; 32], b: &[u32; 32], m: &[u32; 32]| -> [u32; 32] {
        let mut res = [0u32; 32];
        for bit in (0..1024).rev() {
            let mut c = 0u32;
            for r in &mut res {
                let next = (*r << 1) | c;
                c = *r >> 31;
                *r = next;
            }
            if c != 0 || cmp(&res, m) != std::cmp::Ordering::Less {
                sub(&mut res, m);
            }
            if (b[bit / 32] >> (bit % 32)) & 1 != 0 {
                let mut ac = 0u64;
                for i in 0..32 {
                    let s = u64::from(res[i]) + u64::from(a[i]) + ac;
                    res[i] = s as u32;
                    ac = s >> 32;
                }
                if ac != 0 || cmp(&res, m) != std::cmp::Ordering::Less {
                    sub(&mut res, m);
                }
            }
        }
        res
    };

    let mut em_le = em_be;
    em_le.reverse();
    let n = to_limbs(&N_LE);
    let d = to_limbs(&D_LE);
    let m = to_limbs(&em_le);
    let mut sig = [0u32; 32];
    sig[0] = 1;
    for bit in (0..1024).rev() {
        sig = mul_mod(&sig, &sig, &n);
        if (d[bit / 32] >> (bit % 32)) & 1 != 0 {
            sig = mul_mod(&sig, &m, &n);
        }
    }
    let mut sig_le = vec![0u8; 128];
    for (i, limb) in sig.iter().enumerate() {
        sig_le[i * 4..i * 4 + 4].copy_from_slice(&limb.to_le_bytes());
    }
    (N_LE, sig_le)
}

fn make_real_rsa_bikey_and_bisign(
    key_name: &str,
    version: u32,
    sig1_sha1: &[u8; 20],
    sig2_sha1: &[u8; 20],
    sig3_sha1: &[u8; 20],
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (n_le, sig1) = rsa_test_sign_1024(sig1_sha1);
    let (_, sig2) = rsa_test_sign_1024(sig2_sha1);
    let (_, sig3) = rsa_test_sign_1024(sig3_sha1);

    let mut blob = Vec::with_capacity(148);
    blob.extend_from_slice(&0x0000_0206u32.to_le_bytes());
    blob.extend_from_slice(&0x0000_2400u32.to_le_bytes());
    blob.extend_from_slice(b"RSA1");
    blob.extend_from_slice(&1024u32.to_le_bytes());
    blob.extend_from_slice(&65537u32.to_le_bytes());
    blob.extend_from_slice(&n_le);

    let mut bikey = Vec::new();
    bikey.extend_from_slice(key_name.as_bytes());
    bikey.push(0);
    bikey.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    bikey.extend_from_slice(&blob);

    let mut bisign = bikey.clone();
    bisign.extend_from_slice(&(sig1.len() as u32).to_le_bytes());
    bisign.extend_from_slice(&sig1);
    bisign.extend_from_slice(&version.to_le_bytes());
    bisign.extend_from_slice(&(sig2.len() as u32).to_le_bytes());
    bisign.extend_from_slice(&sig2);
    bisign.extend_from_slice(&(sig3.len() as u32).to_le_bytes());
    bisign.extend_from_slice(&sig3);
    (bikey, bisign, sig3)
}

#[test]
fn rsa1_pkcs1_sha1_verification_and_lzo1x_lz4_zlib_decompression_and_answer_framing() {
    use dayz_pbo::wire_structured::{
        DataSignatureAnswerMessage, FileSignatureAnswerMessage, StructuredPboMessage,
        encode_structured_segmented_outbound,
    };

    // 1. Genuine RSA1 PKCS#1 v1.5 SHA-1 verification across PboCatalog + BisignMetadata + PboSessionVerifier (v2!).
    let root = TempDir::new("pbo_real_rsa_sigver2");
    let addons = root.path.join("addons");
    let keys = root.path.join("keys");
    fs::create_dir_all(&addons).unwrap();
    fs::create_dir_all(&keys).unwrap();

    let pbo_bytes = make_pbo_bytes(&[(r"scripts\init.c", b"void Init() { Print(1); }")]);
    let pbo_path = addons.join("Test_Real.pbo");
    fs::write(&pbo_path, &pbo_bytes).unwrap();
    let footer_sha1 = extract_pbo_footer_sha1_from_bytes("Test_Real.pbo", &pbo_bytes).unwrap();
    let parsed_archive = Archive::parse(&pbo_bytes).unwrap();
    let hash2 = compute_bisign_v2_hash2(&parsed_archive, &footer_sha1);
    let hash3: [u8; 20] = Sha1::digest(b"scripts/init.c:level2").into();

    let (bikey_bytes, bisign_v2_bytes, sig3_raw) =
        make_real_rsa_bikey_and_bisign("realtest", 2, &footer_sha1, &hash2, &hash3);
    fs::write(keys.join("realtest.bikey"), &bikey_bytes).unwrap();
    fs::write(addons.join("Test_Real.pbo.realtest.bisign"), &bisign_v2_bytes).unwrap();

    let bikey = BikeyMetadata::parse(&bikey_bytes).unwrap();
    let bisign = BisignMetadata::parse(&bisign_v2_bytes).unwrap();
    bisign
        .verify_pbo_reader(&bikey, &mut Cursor::new(&pbo_bytes))
        .unwrap();

    // Tampered PBO byte fails verify_pbo_reader fail-closed.
    let mut bad_pbo = pbo_bytes.clone();
    let bad_idx = bad_pbo.len() - 25;
    bad_pbo[bad_idx] ^= 0x01;
    assert_eq!(
        bisign.verify_pbo_reader(&bikey, &mut Cursor::new(&bad_pbo)),
        Err(BisignError::SignatureVerificationFailed)
    );

    // Default PboSessionVerifier accepts v2 .bisign + real RSA signature!
    let cfg = PboSessionVerifierConfig {
        expected_gproj_hash: Some(0xABCD_1234),
        ..PboSessionVerifierConfig::default()
    };
    assert_eq!(cfg.min_bisign_version, 2);
    assert!(cfg.verify_rsa_signatures);

    // 2. Test Lzo1x decompression + Zlib stored block + Lz4 block decompression over SegmentedData.
    let manifest = PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("test_real.pbo"),
            name: b"Test_Real.pbo".to_vec(),
            path: b"addons\\Test_Real.pbo".to_vec(),
            hash: footer_sha1.to_vec(),
            signature: bisign_v2_bytes.clone(),
        }],
        gproj_hash: Some(0xABCD_1234),
    };
    let raw_manifest = manifest.encode().unwrap();

    // Build an uncompressed-literal LZ4 block (`token=(15<<4)|0`, ext len, raw bytes)
    let mut lz4_payload = Vec::new();
    if raw_manifest.len() < 15 {
        lz4_payload.push((raw_manifest.len() as u8) << 4);
    } else {
        lz4_payload.push(0xF0);
        let mut extra = raw_manifest.len() - 15;
        while extra >= 255 {
            lz4_payload.push(255);
            extra -= 255;
        }
        lz4_payload.push(extra as u8);
    }
    lz4_payload.extend_from_slice(&raw_manifest);
    assert_eq!(
        decompress_lz4_block(&lz4_payload, raw_manifest.len()).unwrap(),
        raw_manifest
    );

    // Build valid LZO1X literal-only stream (`t = 0` outer literal run `lit + 3` bytes, EOF `0x11 0x00 0x00`).
    let mut lzo_payload = Vec::new();
    assert!(raw_manifest.len() >= 19);
    lzo_payload.push(0x00);
    let mut ext = raw_manifest.len() - 3 - 15;
    while ext >= 255 {
        lzo_payload.push(0x00);
        ext -= 255;
    }
    lzo_payload.push(ext as u8);
    lzo_payload.extend_from_slice(&raw_manifest);
    lzo_payload.extend_from_slice(&[0x11, 0x00, 0x00]); // LZO1X EOF
    assert_eq!(
        decompress_lzo1x(&lzo_payload, raw_manifest.len()).unwrap(),
        raw_manifest
    );

    // Also test LZO1X overlapping RLE match copy + M2 short match!
    let rle_lzo = vec![19, b'A', b'B', 0x40, 0x00, 0x11, 0x00, 0x00]; // lit=2 ("AB"), M2 dist=1, len=3 -> "ABBBB"
    assert_eq!(decompress_lzo1x(&rle_lzo, 5).unwrap(), b"ABBBB");

    // Also test Zlib stored block (`CompressionType::Zlib`) + Adler-32!
    let mut zlib_payload = vec![0x78, 0x01, 0x01]; // CMF=0x78, FLG=0x01, BFINAL=1 BTYPE=00
    let zlen = raw_manifest.len() as u16;
    zlib_payload.extend_from_slice(&zlen.to_le_bytes());
    zlib_payload.extend_from_slice(&(!zlen).to_le_bytes());
    zlib_payload.extend_from_slice(&raw_manifest);
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw_manifest {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    zlib_payload.extend_from_slice(&((b << 16) | a).to_be_bytes());
    assert_eq!(
        decompress_zlib(&zlib_payload, raw_manifest.len()).unwrap(),
        raw_manifest
    );

    // Verify PboSessionVerifier approves Lzo1x, Lz4, AND Zlib compressed Channel 1 manifests with real RSA!
    for (comp, compressed) in [
        (CompressionType::Lzo1x, lzo_payload),
        (CompressionType::Lz4, lz4_payload),
        (CompressionType::Zlib, zlib_payload),
    ] {
        let mut v = PboSessionVerifier::from_server_root(&root.path, cfg.clone()).unwrap();
        v.start(5, 1_000).unwrap();
        let frames = encode_structured_segmented_outbound(
            20,
            PBO_CHANNEL_MANIFEST,
            0,
            raw_manifest.len() as u32,
            comp,
            &compressed,
        )
        .unwrap();
        for frame in &frames {
            v.on_inbound_frame(frame, 1_050);
        }
        assert!(v.is_approved(), "failed for {comp:?}: {:?}", v.state());
    }

    // Verify zip-bomb / malformed Lzo1x stream fails closed with PBO_REJECT_CORRUPTED_DATA.
    let mut bad_comp_v = PboSessionVerifier::from_server_root(&root.path, cfg.clone()).unwrap();
    bad_comp_v.start(5, 1_000).unwrap();
    let bad_frame = encode_structured_segmented_outbound(
        21,
        PBO_CHANNEL_MANIFEST,
        0,
        (MAX_PBO_DECOMPRESSED_LEN as u32) + 1,
        CompressionType::Lzo1x,
        &[0x11, 0x00, 0x00],
    )
    .unwrap();
    let rej = bad_comp_v.on_inbound_frame(&bad_frame[0], 1_050);
    assert!(matches!(
        rej.verdict,
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_CORRUPTED_DATA,
            ..
        })
    ));

    // 3. Test retail FileSignatureAnswer(88) (`>40B` `[sha1_20 || extra_20 || "scripts\\init.c"]`)
    //    and DataSignatureAnswer(78) (`level=2`) under strict RSA verification!
    let mut ask_v = PboSessionVerifier::from_server_root(&root.path, cfg).unwrap();
    ask_v.start(6, 2_000).unwrap();
    ask_v.issue_data_signature_ask(0, 2, 2_050).unwrap();
    let ok_78 = StructuredPboMessage::DataSignatureAnswer(DataSignatureAnswerMessage {
        index: 0,
        filename: "Test_Real.pbo".to_owned(),
        key_name: "realtest".to_owned(),
        key_content: bikey_bytes.clone(),
        signature: sig3_raw.clone(),
        hash: hash3.to_vec(),
        version: 2,
        level: 2,
    })
    .encode()
    .unwrap();
    ask_v.on_inbound_frame(&ok_78, 2_100);
    assert!(ask_v.is_approved());

    let mut file_v = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    file_v.start(7, 3_000).unwrap();
    file_v
        .issue_file_signature_ask("Test_Real.pbo", 2, 3_050)
        .unwrap();
    let mut retail_hash_40_plus = Vec::with_capacity(64);
    retail_hash_40_plus.extend_from_slice(&hash3);
    retail_hash_40_plus.extend_from_slice(&[0xEE; 20]);
    retail_hash_40_plus.extend_from_slice(br"scripts\init.c");
    let (_, sig_for_retail_40_plus) =
        rsa_test_sign_1024(&Sha1::digest(&retail_hash_40_plus).into());
    let ok_88 = StructuredPboMessage::FileSignatureAnswer(FileSignatureAnswerMessage {
        index: 0,
        file_name: "Test_Real.pbo".to_owned(),
        key_name: "realtest".to_owned(),
        key_content: bikey_bytes.clone(),
        signature: sig_for_retail_40_plus,
        data_to_hash: retail_hash_40_plus,
        version: 2,
        level: 2,
    })
    .encode()
    .unwrap();
    file_v.on_inbound_frame(&ok_88, 3_100);
    assert!(file_v.is_approved());

    // Tamper 1 bit of sig3_raw -> FileSignatureAnswer MUST reject fail-closed!
    let mut bad_sig = sig3_raw;
    bad_sig[0] ^= 0x01;
    let mut bad_file_v = PboSessionVerifier::from_server_root(
        &root.path,
        PboSessionVerifierConfig::default(),
    )
    .unwrap();
    bad_file_v.start(8, 4_000).unwrap();
    bad_file_v
        .issue_file_signature_ask("Test_Real.pbo", 2, 4_050)
        .unwrap();
    let bad_88 = StructuredPboMessage::FileSignatureAnswer(FileSignatureAnswerMessage {
        index: 0,
        file_name: "Test_Real.pbo".to_owned(),
        key_name: "realtest".to_owned(),
        key_content: bikey_bytes,
        signature: bad_sig,
        data_to_hash: hash3.to_vec(),
        version: 2,
        level: 2,
    })
    .encode()
    .unwrap();
    let mut bad_step = bad_file_v.on_inbound_frame(&bad_88, 4_100);
    assert!(matches!(
        bad_step.verdict.take(),
        Some(PboSessionVerdict::Rejected {
            code: PBO_REJECT_INVALID_SIGNATURE,
            ..
        })
    ));
}

#[test]
#[ignore = "requires local DayZServer installation under C:\\Program Files (x86)\\Steam\\steamapps\\common\\DayZServer"]
fn local_installed_dayz_bikey_and_bisign_verify() {
    let dayz_root = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer");
    let dayz_bikey_path = dayz_root.join("keys").join("dayz.bikey");
    let dayz_bikey = BikeyMetadata::from_file(&dayz_bikey_path).unwrap();
    assert_eq!(dayz_bikey.key_name, "dayz");
    assert_eq!(dayz_bikey.key_bit_length, Some(1024));

    let wrong_bikey = BikeyMetadata::parse(&make_bikey_bytes("dayz", 0x77)).unwrap();
    let mut allowlist = BikeyAllowlist::new();
    allowlist.insert(dayz_bikey.clone());

    for pbo_name in ["ai.pbo", "weapons_data.pbo", "gear_tools.pbo"] {
        let pbo_path = dayz_root.join("addons").join(pbo_name);
        let bisign_path = dayz_root
            .join("addons")
            .join(format!("{pbo_name}.dayz.bisign"));
        let bisign = BisignMetadata::from_file(&bisign_path).unwrap();

        let mut file = fs::File::open(&pbo_path).unwrap();
        bisign.verify_pbo_reader(&dayz_bikey, &mut file).unwrap();

        // Wrong bikey MUST fail closed.
        assert_eq!(
            bisign.verify_pbo_reader(&wrong_bikey, &mut Cursor::new(fs::read(&pbo_path).unwrap())),
            Err(BisignError::SignatureVerificationFailed)
        );
    }

    // Verify full PboVerificationEngine strict RSA manifest verification & tamper rejection on ai.pbo.
    let ai_path = dayz_root.join("addons").join("ai.pbo");
    let mut ai_bytes = fs::read(&ai_path).unwrap();
    let ai_sig_bytes = fs::read(dayz_root.join("addons").join("ai.pbo.dayz.bisign")).unwrap();
    let ai_sha = extract_pbo_footer_sha1_from_bytes("ai.pbo", &ai_bytes).unwrap();
    let ai_sig = BisignMetadata::parse(&ai_sig_bytes).unwrap();

    let mut catalog = PboCatalog::new();
    catalog
        .insert(
            PboCatalogEntry::new(
                "ai.pbo",
                "addons\\ai.pbo",
                ai_bytes.len() as u64,
                ai_sha,
                vec![ai_sig.clone()],
            )
            .unwrap(),
        )
        .unwrap();

    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            verify_rsa_signatures: true,
            min_bisign_version: 2,
            allowed_bikeys: allowlist,
            require_client_gproj_hash: false,
            ..PboVerificationPolicy::default()
        },
    );
    let ok = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("ai.pbo"),
            name: b"ai.pbo".to_vec(),
            path: b"addons\\ai.pbo".to_vec(),
            hash: ai_sha.to_vec(),
            signature: ai_sig_bytes.clone(),
        }],
        gproj_hash: None,
    });
    assert!(ok.approved, "stock ai.pbo rejected: {}", ok.detail);

    // Flip 1 byte inside ai.pbo payload -> verify_pbo_reader rejects fail-closed.
    ai_bytes[165] ^= 0x01;
    assert_eq!(
        ai_sig.verify_pbo_reader(&dayz_bikey, &mut Cursor::new(&ai_bytes)),
        Err(BisignError::SignatureVerificationFailed)
    );

    // Flip 1 byte inside ai.pbo.dayz.bisign sig1 -> Engine MUST reject fail-closed with SignatureBytesMismatch.
    let mut bad_sig = ai_sig_bytes;
    let sig1_byte_idx = bad_sig.len() - (128 + 4 + 128 + 4 + 4 + 128);
    bad_sig[sig1_byte_idx] ^= 0x01;
    let bad = engine.evaluate_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: deterministic_entry_id("ai.pbo"),
            name: b"ai.pbo".to_vec(),
            path: b"addons\\ai.pbo".to_vec(),
            hash: ai_sha.to_vec(),
            signature: bad_sig,
        }],
        gproj_hash: None,
    });
    assert!(!bad.approved);
    assert_eq!(bad.status, PboVerdictStatus::SignatureInvalidOrUntrusted);
}

#[test]
#[ignore = "requires local DayZServer installation under C:\\Program Files (x86)\\Steam\\steamapps\\common\\DayZServer"]
fn local_dayz_server_addons_catalog_smoke_test() {
    let addons = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\addons");
    let keys = PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\DayZServer\keys");
    let catalog = PboCatalog::scan_directory(&addons, &PboScanConfig::default()).unwrap();
    assert!(!catalog.is_empty());
    assert!(catalog.entries().iter().all(|e| !e.bisigns.is_empty()));

    let bikeys = BikeyAllowlist::scan_directory(&keys, 64).unwrap();
    assert!(bikeys.get_by_name("dayz").is_some());

    let engine = PboVerificationEngine::new(
        catalog.clone(),
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            allowed_bikeys: bikeys,
            require_client_gproj_hash: false,
            ..PboVerificationPolicy::default()
        },
    );
    let challenge = engine.build_challenge().unwrap();
    assert_eq!(
        challenge.entries.len(),
        engine.policy().allowed_bikeys.len()
    );
    let mods_msg = engine.build_challenge_mods().unwrap();
    assert!(mods_msg.mods.iter().any(|b| b.mod_id == -1 && !b.pbo_hashes.is_empty()));
}

#[test]
fn bohemia_crc32_and_challenge_mods_and_verdict_word_mapping() {
    assert_eq!(bohemia_crc32(b""), 0);
    assert_ne!(bohemia_crc32(b"Project { id=\"dayz\"; }\n"), 0);

    // Exact Section 7 retail QFBank::SetPrefix hash37 vectors (`0x140B010B0`).
    assert_eq!(bohemia_prefix_hash37("DZ\\AI\\"), 0xAB3C_8FBC);
    assert_eq!(bohemia_prefix_hash37("DZ\\AI"), 0xAB3C_8FBC);
    assert_eq!(bohemia_prefix_hash37("dz/ai"), 0xAB3C_8FBC);
    assert_eq!(bohemia_prefix_hash37("bin\\"), 0x004E_005D);
    assert_eq!(bohemia_prefix_hash37("bin"), 0x004E_005D);
    assert_eq!(bohemia_prefix_hash37("Core\\"), 0x0B67_609D);
    assert_eq!(bohemia_prefix_hash37("Core"), 0x0B67_609D);
    let mods_msg = PboChallengeModsMessage {
        mods: vec![
            PboModHashBucket {
                mod_id: -1,
                pbo_hashes: vec![0x1122_3344, 0xAABB_CCDD],
            },
            PboModHashBucket {
                mod_id: 254_265_062,
                pbo_hashes: vec![0xDEAD_BEEF],
            },
        ],
        gproj_hash: 0xFCE1_BC6E,
    };
    let encoded = mods_msg.encode().unwrap();
    assert_eq!(
        classify_raw_pbo_payload(PBO_CHANNEL_MANIFEST, &encoded),
        Ok(Some(PboChannelKind::ChallengeMods))
    );
    assert_eq!(PboChallengeModsMessage::decode(&encoded).unwrap(), mods_msg);

    let raw_frames = mods_msg.encode_segmented_raw(77).unwrap();
    assert_eq!(raw_frames.len(), 1);
    let mut rx = SegmentedDataReceiver::new();
    let done = rx
        .feed(SegmentedWireMessage::decode_payload(&raw_frames[0]).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(done.user_arg, 2);
    assert_eq!(done.pbo_channel, Some(PboChannelKind::ChallengeMods));
    assert_eq!(
        PboChallengeModsMessage::decode(&done.payload).unwrap(),
        mods_msg
    );

    let retail_entry = PboManifestEntry {
        entry_id: (-1i64) as u64,
        name: b"scripts.pbo".to_vec(),
        path: b"dz\\scripts\\".to_vec(),
        signature: b"sig-blob".to_vec(),
        hash: b"dta\\scripts.pbo".to_vec(),
    };
    assert_eq!(retail_entry.mod_id(), -1);
    assert_eq!(retail_entry.prefix(), b"dz\\scripts\\");
    assert_eq!(retail_entry.sig_or_hash_blob(), b"sig-blob");
    assert_eq!(retail_entry.full_path(), b"dta\\scripts.pbo");

    let expected_codes = [
        (0u16, 0x71u32),
        (1, 0x72),
        (2, 0x73),
        (3, 0x74),
        (4, 0x75),
        (5, 0x76),
        (6, 0x77),
        (7, 0x7B),
        (8, 0x7C),
        (9, 0x7D),
        (10, 0x7F),
        (11, 0x86),
        (99, 0x71),
    ];
    for (word, code) in expected_codes {
        assert_eq!(map_retail_verdict_word(word), code);
    }
}

#[test]
fn evaluate_phase_b_manifest_retail_empty_and_mismatch_bisign() {
    let dir = TempDir::new("phase_b_retail");
    // Helper to build a minimal valid PBO with a Vers 'prefix' extension and member entries.
    fn make_pbo_with_prefix(prefix: &str, members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut raw = Vec::new();
        raw.push(0);
        raw.extend_from_slice(&0x5665_7273u32.to_le_bytes()); // 'Vers'
        raw.extend_from_slice(&[0u8; 16]);
        raw.extend_from_slice(b"prefix\0");
        raw.extend_from_slice(prefix.as_bytes());
        raw.push(0);
        raw.push(0);
        for &(name, data) in members {
            raw.extend_from_slice(name.as_bytes());
            raw.push(0);
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
        }
        raw.extend_from_slice(&[0u8; 21]);
        for &(_, data) in members {
            raw.extend_from_slice(data);
        }
        let digest: [u8; 20] = Sha1::digest(&raw).into();
        raw.push(0);
        raw.extend_from_slice(&digest);
        raw
    }

    let scripts_pbo = make_pbo_with_prefix("scripts", &[("scripts/init.c", b"void main() {}")]);
    let ai_pbo = make_pbo_with_prefix("DZ\\AI", &[("config.bin", b"bin-only")]);
    let mut ebo_sakhal = Vec::new();
    ebo_sakhal.push(0);
    ebo_sakhal.extend_from_slice(&0x5665_7273u32.to_le_bytes());
    ebo_sakhal.extend_from_slice(&[0u8; 16]);
    ebo_sakhal.extend_from_slice(b"prefix\0DZ\\worlds\\sakhal\\world\0\0");
    ebo_sakhal.extend_from_slice(&[0xBB; 64]);

    let pbo_sha: [u8; 20] = Sha1::digest(&scripts_pbo[..scripts_pbo.len() - 21]).into();
    let (bikey_bytes, bisign_bytes, _) =
        make_real_rsa_bikey_and_bisign("retail", 3, &pbo_sha, &pbo_sha, &pbo_sha);
    let bikey = BikeyMetadata::parse(&bikey_bytes).unwrap();
    let mut allowlist = BikeyAllowlist::new();
    allowlist.insert(bikey);

    fs::write(dir.path.join("scripts.pbo"), &scripts_pbo).unwrap();
    fs::write(dir.path.join("scripts.pbo.retail.bisign"), &bisign_bytes).unwrap();
    fs::write(dir.path.join("ai.pbo"), &ai_pbo).unwrap();
    fs::write(dir.path.join("ai.pbo.retail.bisign"), &bisign_bytes).unwrap();
    fs::write(dir.path.join("worlds_sakhal.ebo"), &ebo_sakhal).unwrap();
    fs::write(dir.path.join("worlds_sakhal.ebo.retail.bisign"), &bisign_bytes).unwrap();

    let catalog = PboCatalog::scan_directory(&dir.path, &PboScanConfig::default()).unwrap();
    assert_eq!(catalog.len(), 3);
    let scripts_hash3 = catalog.get_by_bank_prefix("scripts\\").unwrap().hash3.unwrap();
    let ai_hash3 = catalog.get_by_bank_prefix("dz\\ai").unwrap().hash3.unwrap();
    assert_eq!(scripts_hash3, <[u8; 20]>::from(Sha1::digest(b"void main() {}")));
    assert_eq!(ai_hash3, <[u8; 20]>::from(Sha1::digest(b"gnihton")));
    assert!(catalog.get_by_bank_prefix("DZ\\worlds\\sakhal\\world\\").unwrap().hash3.is_none());

    let engine = PboVerificationEngine::new(
        catalog,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            expected_gproj_hash: Some(0xFCE1_BC6E),
            require_client_gproj_hash: true,
            allowed_bikeys: allowlist,
            ..PboVerificationPolicy::default()
        },
    );

    // Ch0 user_arg is allowlisted bikey count (1), Ch1 Phase A user_arg is mod bucket count (1: mod_id = -1).
    let ch0 = engine.encode_challenge_frames(1, 999).unwrap();
    let ch0_msg = SegmentedWireMessage::decode_payload(&ch0[0]).unwrap();
    match ch0_msg {
        SegmentedWireMessage::CompressedData { user_arg, data, .. } => {
            assert_eq!(user_arg, 1);
            let ch0_decoded = PboChallengeMessage::decode(data).unwrap();
            assert_eq!(ch0_decoded.entries.len(), 1);
            assert_eq!(ch0_decoded.entries[0].name, b"retail");
        }
        other => panic!("unexpected Ch0 frame: {other:?}"),
    }
    let ch1_a = engine.encode_challenge_mods_frames(2).unwrap();
    let ch1_a_msg = SegmentedWireMessage::decode_payload(&ch1_a[0]).unwrap();
    match ch1_a_msg {
        SegmentedWireMessage::CompressedData { user_arg, data, .. } => {
            assert_eq!(user_arg, 1);
            let decoded = PboChallengeModsMessage::decode(data).unwrap();
            assert_eq!(decoded.gproj_hash, 0xFCE1_BC6E);
            assert_eq!(decoded.mods.len(), 1);
            assert_eq!(decoded.mods[0].mod_id, -1);
            assert_eq!(decoded.mods[0].pbo_hashes.len(), 3);
        }
        other => panic!("unexpected Ch1 Phase A frame: {other:?}"),
    }

    // 1. Phase B count == 0 with matching gproj_hash approves cleanly.
    let ok_empty = engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: Vec::new(),
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(ok_empty.approved);
    assert_eq!(ok_empty.verified_count, 3);

    // 2. Phase B count == 0 with wrong gproj_hash rejects GprojHashMismatch.
    let bad_gproj = engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: Vec::new(),
        gproj_hash: Some(0xDEAD_BEEF),
    });
    assert!(!bad_gproj.approved);
    assert_eq!(bad_gproj.status, PboVerdictStatus::GprojHashMismatch);

    // 3. Retail Phase B (f1=bank_prefix, f2=build/version metadata or empty, f3=20B hash3, f4=full_path)
    //    approves scripts.pbo + DZ\AI\ (hash3=SHA1("gnihton")) + .ebo, while unknown client bank fails closed
    //    under allow_extra_client_pbos=false.
    let valid_retail_entries = vec![
        PboManifestEntry {
            entry_id: 128_303,
            name: b"scripts\\".to_vec(),
            path: b"F42DCF10".to_vec(), // retail PBO version/hash metadata in f2 (`[rdi+0x80]`)
            signature: scripts_hash3.to_vec(),
            hash: b"C:\\DayZ\\dta\\scripts.pbo".to_vec(),
        },
        PboManifestEntry {
            entry_id: 128_303,
            name: b"dz\\ai\\".to_vec(), // case-insensitive bank_prefix lookup
            path: Vec::new(),
            signature: ai_hash3.to_vec(),
            hash: b"C:\\DayZ\\addons\\ai.pbo".to_vec(),
        },
        PboManifestEntry {
            entry_id: 128_303,
            name: b"DZ\\worlds\\sakhal\\world\\".to_vec(),
            path: b"A1B2C3D4".to_vec(),
            signature: vec![0x77; 20], // skipped when .ebo has hash3 == None
            hash: b"C:\\DayZ\\sakhal\\addons\\worlds_sakhal.ebo".to_vec(),
        },
    ];
    let ok_retail = engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: valid_retail_entries.clone(),
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(ok_retail.approved, "unexpected rejection: {}", ok_retail.detail);

    let mut extra_entries = valid_retail_entries.clone();
    extra_entries.push(PboManifestEntry {
        entry_id: 1,
        name: b"unknown\\optional\\".to_vec(),
        path: b"other".to_vec(),
        signature: vec![0x99; 20],
        hash: b"C:\\DayZ\\@mod\\addons\\extra.pbo".to_vec(),
    });
    let rej_extra = engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: extra_entries.clone(),
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(!rej_extra.approved);
    assert_eq!(rej_extra.status, PboVerdictStatus::UnauthorizedExtraPbo);

    let mut allow_extra_policy = engine.policy().clone();
    allow_extra_policy.allow_extra_client_pbos = true;
    let allow_extra_engine = PboVerificationEngine::new(engine.catalog().clone(), allow_extra_policy);
    let ok_extra = allow_extra_engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: extra_entries,
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(ok_extra.approved, "allow_extra_client_pbos rejected: {}", ok_extra.detail);

    // 4. Wrong 20B hash3 on matched bank rejects HashMismatch.
    let mut wrong_hash3 = ai_hash3;
    wrong_hash3[0] ^= 0xFF;
    let rej_hash3 = engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 128_303,
            name: b"DZ\\AI\\".to_vec(),
            path: b"F42DCF10".to_vec(),
            signature: wrong_hash3.to_vec(),
            hash: b"C:\\DayZ\\addons\\ai.pbo".to_vec(),
        }],
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(!rej_hash3.approved);
    assert_eq!(rej_hash3.status, PboVerdictStatus::HashMismatch);

    // 5. Empty server allowed_bikeys under Strict fails closed with SignatureInvalidOrUntrusted (`0x78`).
    let mut no_keys_policy = engine.policy().clone();
    no_keys_policy.allowed_bikeys = BikeyAllowlist::new();
    let no_keys_engine = PboVerificationEngine::new(engine.catalog().clone(), no_keys_policy);
    let rej_no_keys = no_keys_engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: Vec::new(),
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(!rej_no_keys.approved);
    assert_eq!(rej_no_keys.status, PboVerdictStatus::SignatureInvalidOrUntrusted);
    assert_eq!(map_outcome_reject_code(&rej_no_keys), PBO_REJECT_UNTRUSTED_KEY);

    // 6. HashOnly policy accepts matching 20B hash3 even without key_name check.
    let mut hash_only_policy = engine.policy().clone();
    hash_only_policy.signature_level = SignatureVerificationLevel::HashOnly;
    let hash_only_engine = PboVerificationEngine::new(engine.catalog().clone(), hash_only_policy);
    let ok_hash_only = hash_only_engine.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 128_303,
            name: b"DZ\\AI\\".to_vec(),
            path: Vec::new(),
            signature: ai_hash3.to_vec(),
            hash: b"C:\\DayZ\\addons\\ai.pbo".to_vec(),
        }],
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(ok_hash_only.approved, "unexpected HashOnly reject: {}", ok_hash_only.detail);

    // 7. A regular `.pbo` missing `hash3` in catalog must fail closed (only `.ebo` may skip `hash3`).
    let pbo_no_hash3 = dir.path.join("no_sig.pbo");
    fs::write(&pbo_no_hash3, make_pbo_with_prefix("nosig\\", &[("a.bin", b"data")])).unwrap();
    let cat2 = PboCatalog::scan_directory(&dir.path, &PboScanConfig::default()).unwrap();
    let eng2 = PboVerificationEngine::new(
        cat2,
        PboVerificationPolicy {
            signature_level: SignatureVerificationLevel::Strict,
            expected_gproj_hash: Some(0xFCE1_BC6E),
            require_client_gproj_hash: true,
            allowed_bikeys: engine.policy().allowed_bikeys.clone(),
            ..PboVerificationPolicy::default()
        },
    );
    let rej_no_hash3 = eng2.evaluate_phase_b_manifest(&PboManifestMessage {
        entries: vec![PboManifestEntry {
            entry_id: 128_303,
            name: b"nosig\\".to_vec(),
            path: Vec::new(),
            signature: vec![0xAA; 20],
            hash: b"C:\\DayZ\\addons\\no_sig.pbo".to_vec(),
        }],
        gproj_hash: Some(0xFCE1_BC6E),
    });
    assert!(!rej_no_hash3.approved);
    assert_eq!(rej_no_hash3.status, PboVerdictStatus::HashMismatch);
}

#[test]
fn catalog_scans_encrypted_ebo_plaintext_vers_prefix_and_bisign() {
    let dir = TempDir::new("ebo_vers_scan");
    // Build synthetic .ebo: plaintext 'Vers' extension header + non-0x00 encrypted tail (byte -21 = 0xAA).
    let mut ebo = Vec::new();
    ebo.push(0); // empty entry name
    ebo.extend_from_slice(&0x5665_7273u32.to_le_bytes()); // 'Vers'
    ebo.extend_from_slice(&[0u8; 16]); // 4 zero u32 header fields
    ebo.extend_from_slice(b"prefix\0DZ\\worlds\\nasdara\\world\0");
    ebo.extend_from_slice(b"hash\0");
    let fake_hash_hex = "0123456789abcdef0123456789abcdef01234567";
    ebo.extend_from_slice(fake_hash_hex.as_bytes());
    ebo.push(0);
    ebo.push(0); // end of Vers property pairs
    ebo.extend_from_slice(&[0xAA; 64]); // encrypted remainder without 0x00 PBO footer marker

    let bisign = make_bisign_bytes("dayz", 0x55, 3, 0x22);
    let addons = dir.path.join("nasdara").join("addons");
    fs::create_dir_all(&addons).unwrap();
    fs::write(addons.join("worlds_nasdara.ebo"), &ebo).unwrap();
    fs::write(addons.join("worlds_nasdara.ebo.dayz.bisign"), &bisign).unwrap();

    let catalog = PboCatalog::scan_server_root(
        &dir.path,
        &PboScanConfig {
            verify_full_sha1: true,
            ..PboScanConfig::default()
        },
    )
    .unwrap();
    assert_eq!(catalog.len(), 1);
    let entry = catalog.get_by_name("worlds_nasdara.ebo").unwrap();
    assert_eq!(entry.bank_prefix, "DZ\\worlds\\nasdara\\world\\");
    assert_eq!(
        entry.prefix_hash37,
        bohemia_prefix_hash37("DZ\\worlds\\nasdara\\world\\")
    );
    assert_eq!(entry.bisigns.len(), 1);
    assert!(!entry.full_sha1_verified);
}

#[test]
fn multi_mod_same_pbo_name_cfg_patches_wrp_and_bikey_isolation() {
    fn build_rap_config_bin(addons: &[&str]) -> Vec<u8> {
        let mut root = Vec::new();
        root.push(0); // inherited
        root.push(1); // 1 class in root
        root.push(0); // entry_type = Class
        root.extend_from_slice(b"CfgPatches\0");
        let patch_body_offset_pos = root.len();
        root.extend_from_slice(&0u32.to_le_bytes());

        let patch_body_offset = 16u32 + root.len() as u32;
        root[patch_body_offset_pos..patch_body_offset_pos + 4]
            .copy_from_slice(&patch_body_offset.to_le_bytes());

        let mut body = Vec::new();
        body.push(0); // inherited
        body.push(addons.len() as u8);
        for addon in addons {
            body.push(0); // entry_type = Class
            body.extend_from_slice(addon.as_bytes());
            body.push(0);
            body.extend_from_slice(&0u32.to_le_bytes());
        }

        let mut out = Vec::new();
        out.extend_from_slice(b"\0raP");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        let enum_offset = 16u32 + root.len() as u32 + body.len() as u32;
        out.extend_from_slice(&enum_offset.to_le_bytes());
        out.extend_from_slice(&root);
        out.extend_from_slice(&body);
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    fn make_pbo_with_vers(prefix: &str, members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut raw = Vec::new();
        raw.push(0);
        raw.extend_from_slice(&0x5665_7273u32.to_le_bytes());
        raw.extend_from_slice(&[0u8; 16]);
        raw.extend_from_slice(b"prefix\0");
        raw.extend_from_slice(prefix.as_bytes());
        raw.push(0);
        raw.push(0);
        for &(name, data) in members {
            raw.extend_from_slice(name.as_bytes());
            raw.push(0);
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&0u32.to_le_bytes());
            raw.extend_from_slice(&(data.len() as u32).to_le_bytes());
        }
        raw.extend_from_slice(&[0u8; 21]);
        for &(_, data) in members {
            raw.extend_from_slice(data);
        }
        let digest: [u8; 20] = Sha1::digest(&raw).into();
        raw.push(0);
        raw.extend_from_slice(&digest);
        raw
    }

    let root = TempDir::new("multi_mod_cfg_wrp");
    fs::create_dir_all(root.path.join("dta")).unwrap();
    fs::create_dir_all(root.path.join("keys")).unwrap();
    fs::create_dir_all(root.path.join("@CF").join("addons")).unwrap();
    fs::create_dir_all(root.path.join("@CF").join("keys")).unwrap();
    fs::create_dir_all(root.path.join("@WorldMod").join("addons")).unwrap();
    fs::create_dir_all(root.path.join("@WorldMod").join("keys")).unwrap();
    fs::create_dir_all(root.path.join("@SrvOnly").join("addons")).unwrap();

    let vanilla_scripts = make_pbo_with_vers(
        "scripts",
        &[("scripts/base.c", b"int base_fn() { return 1; }")],
    );
    let cf_cfg = build_rap_config_bin(&["CF_Scripts", "CF_XML"]);
    let cf_scripts = make_pbo_with_vers(
        "JM\\CF\\Scripts",
        &[
            ("config.bin", &cf_cfg),
            ("scripts/cf.c", b"int cf_fn() { return 2; }"),
        ],
    );
    let world_cpp = b"/* world */ class CfgPatches { class CustomMap_World { units[]={}; }; };";
    let world_pbo = make_pbo_with_vers(
        "custommap\\world",
        &[
            ("config.cpp", world_cpp),
            ("custommap.wrp", b"OPRW-fake-wrp"),
        ],
    );
    let srv_scripts = make_pbo_with_vers(
        "srvonly\\scripts",
        &[("scripts/secret.c", b"void secret() {}")],
    );

    let srv_key = make_bikey_bytes("dayz", 0x11);
    let cf_key = make_bikey_bytes("cf_key", 0x22);
    let world_key = make_bikey_bytes("world_key", 0x33);
    fs::write(root.path.join("keys").join("dayz.bikey"), &srv_key).unwrap();
    fs::write(root.path.join("@CF").join("keys").join("cf_key.bikey"), &cf_key).unwrap();
    fs::write(
        root.path.join("@WorldMod").join("keys").join("world_key.bikey"),
        &world_key,
    )
    .unwrap();
    fs::write(
        root.path.join("@CF").join("meta.cpp"),
        "// publishedid = 999;\nother_publishedid = 888;\nprotocol = 1; publishedid = 1559212036; name = \"CF\";\n",
    )
    .unwrap();

    fs::write(root.path.join("dta").join("scripts.pbo"), &vanilla_scripts).unwrap();
    fs::write(
        root.path.join("dta").join("scripts.pbo.dayz.bisign"),
        make_bisign_bytes("dayz", 0x11, 3, 1),
    )
    .unwrap();
    // Same filename `scripts.pbo` in `@CF\addons\` and `@SrvOnly\addons\` MUST scan cleanly!
    fs::write(
        root.path.join("@CF").join("addons").join("scripts.pbo"),
        &cf_scripts,
    )
    .unwrap();
    fs::write(
        root.path
            .join("@CF")
            .join("addons")
            .join("scripts.pbo.cf_key.bisign"),
        make_bisign_bytes("cf_key", 0x22, 3, 2),
    )
    .unwrap();
    fs::write(
        root.path.join("@WorldMod").join("addons").join("worldmap.pbo"),
        &world_pbo,
    )
    .unwrap();
    fs::write(
        root.path
            .join("@WorldMod")
            .join("addons")
            .join("worldmap.pbo.world_key.bisign"),
        make_bisign_bytes("world_key", 0x33, 3, 3),
    )
    .unwrap();
    fs::write(
        root.path.join("@SrvOnly").join("addons").join("scripts.pbo"),
        &srv_scripts,
    )
    .unwrap();

    let scan = PboCatalog::scan_server_root_with_mods(
        &root.path,
        &[
            PathBuf::from("@CF"),
            PathBuf::from("@CF"), // duplicate identical path must deduplicate cleanly
            PathBuf::from("@WorldMod"),
        ],
        &[PathBuf::from("@SrvOnly")],
        true,
    )
    .unwrap();

    assert_eq!(scan.catalog.len(), 4);
    assert_eq!(scan.bikeys.len(), 3);
    assert_eq!(scan.mods_loaded.len(), 3);
    let mods: &[ModSummary] = &scan.mods_loaded;

    assert_eq!(mods[0].name, "@CF");
    assert_eq!(mods[0].published_id, Some(1_559_212_036));
    assert_eq!(
        mods[0].cfg_patches_addons,
        vec!["CF_Scripts".to_owned(), "CF_XML".to_owned()]
    );
    assert!(mods[0].wrp_paths.is_empty());

    assert_eq!(mods[1].name, "@WorldMod");
    assert_eq!(mods[1].published_id, None);
    assert_eq!(mods[1].cfg_patches_addons, vec!["CustomMap_World".to_owned()]);
    assert_eq!(
        mods[1].wrp_paths,
        vec!["custommap\\world\\custommap.wrp".to_owned()]
    );

    assert_eq!(mods[2].kind, LoadedModKind::ServerMod);

    // Distinct source paths for vanilla vs @CF vs @SrvOnly `scripts.pbo`!
    let dta_scripts = scan.catalog.get_by_bank_prefix("scripts\\").unwrap();
    let cf_scripts_entry = scan.catalog.get_by_bank_prefix("JM\\CF\\Scripts\\").unwrap();
    let srv_entry = scan.catalog.get_by_bank_prefix("srvonly\\scripts\\").unwrap();
    assert!(!scan.catalog.is_entry_server_only(dta_scripts));
    assert!(!scan.catalog.is_entry_server_only(cf_scripts_entry));
    assert!(scan.catalog.is_entry_server_only(srv_entry));
    assert_ne!(
        scan.catalog.source_path("dta\\scripts.pbo").unwrap(),
        scan.catalog.source_path("@CF\\addons\\scripts.pbo").unwrap()
    );

    // Ch1 Phase A contains `-1` (vanilla), `0` (@WorldMod without meta.cpp), and `1559212036` (@CF), excluding `@SrvOnly`.
    let engine = PboVerificationEngine::new(
        scan.catalog.clone(),
        PboVerificationPolicy {
            expected_gproj_hash: Some(0xFCE1_BC6E),
            allowed_bikeys: scan.bikeys.clone(),
            ..PboVerificationPolicy::default()
        },
    );
    let phase_a = engine.build_challenge_mods().unwrap();
    assert_eq!(phase_a.mods.len(), 3);
    assert!(phase_a.mods.iter().any(|b| b.mod_id == -1 && b.pbo_hashes.len() == 1));
    assert!(phase_a.mods.iter().any(|b| b.mod_id == 0 && b.pbo_hashes.len() == 1));
    assert!(
        phase_a
            .mods
            .iter()
            .any(|b| b.mod_id == 1_559_212_036 && b.pbo_hashes == vec![cf_scripts_entry.prefix_hash37])
    );
    assert!(
        !phase_a
            .mods
            .iter()
            .flat_map(|b| &b.pbo_hashes)
            .any(|&h| h == srv_entry.prefix_hash37)
    );
}
