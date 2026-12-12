use dayz_query::rules::*;
use dayz_query::{MAX_DATAGRAM, MAX_STRING};

const CAPTURE: &[u8] = include_bytes!("../fixtures/dayz130-fresh10-rules.bin");
fn escape(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for &byte in bytes {
        match byte {
            0 => out.extend([1, 2]),
            1 => out.extend([1, 1]),
            255 => out.extend([1, 3]),
            _ => out.push(byte),
        }
    }
    out
}
fn pages(payload: &[u8], width: usize) -> Rules {
    let escaped = escape(payload);
    let count = escaped.len().div_ceil(width);
    assert!(count <= 255);
    Rules {
        entries: escaped
            .chunks(width)
            .enumerate()
            .map(|(index, value)| Rule {
                key: vec![(index + 1) as u8, count as u8],
                value: value.to_vec(),
            })
            .collect(),
    }
}
fn native_payload() -> Vec<u8> {
    vec![2, 0, 0, 0, 0, 1, 4, b'd', b'a', b'y', b'z', 0]
}

#[test]
fn native_rules_roundtrip_and_report_zero_mods_plus_vanilla_signature() {
    let rules = decode_rules(CAPTURE).unwrap();
    assert_eq!(rules.entries.len(), 10);
    assert_eq!(encode_rules(&rules).unwrap(), CAPTURE);
    assert!(
        rules
            .entries
            .iter()
            .any(|r| r.key == b"island" && r.value == b"chernarusplus")
    );
    let metadata = decode_dayz_v2(&rules).unwrap();
    assert_eq!(metadata.version, 2);
    assert_eq!(metadata.flags, 0);
    assert_eq!(metadata.dlc_mask, 0);
    assert!(metadata.mods.is_empty());
    assert_eq!(metadata.signatures, ["dayz"]);
    assert_eq!(metadata.description.as_deref(), Some(""));
    assert_eq!(rules.entries[0].value, escape(&native_payload()));
    assert_eq!(
        rules_request(None),
        *include_bytes!("../fixtures/dayz130-rules-request.bin")
    );
    assert_eq!(
        rules_request(Some([1, 2, 0, 255])),
        [255, 255, 255, 255, 86, 1, 2, 0, 255]
    );
}

#[test]
fn all_incomplete_native_rules_datagrams_are_rejected() {
    for length in 0..CAPTURE.len() {
        assert!(
            decode_rules(&CAPTURE[..length]).is_err(),
            "accepted {length}"
        );
    }
    let mut extra = CAPTURE.to_vec();
    extra.push(0);
    assert_eq!(
        decode_rules(&extra).unwrap_err().kind,
        ErrorKind::TrailingData
    );
}

#[test]
fn outer_codec_preserves_binary_octets_duplicates_order_and_empty_fields() {
    let rules = Rules {
        entries: vec![
            Rule {
                key: vec![255, 128],
                value: vec![1, 2, 255, 254],
            },
            Rule {
                key: b"duplicate".to_vec(),
                value: vec![],
            },
            Rule {
                key: b"duplicate".to_vec(),
                value: b"second".to_vec(),
            },
            Rule {
                key: vec![],
                value: vec![],
            },
        ],
    };
    assert_eq!(decode_rules(&encode_rules(&rules).unwrap()).unwrap(), rules);
    assert_eq!(
        decode_rules(b"\xff\xff\xff\xffE\0\0")
            .unwrap()
            .entries
            .len(),
        0
    );
}

#[test]
fn header_count_field_and_packet_limits_fail_closed() {
    assert_eq!(
        decode_rules(b"\xfe\xff\xff\xff").unwrap_err().kind,
        ErrorKind::SplitUnsupported
    );
    assert_eq!(
        decode_rules(b"bad!").unwrap_err().kind,
        ErrorKind::InvalidHeader
    );
    assert_eq!(
        decode_rules(b"\xff\xff\xff\xffI").unwrap_err().kind,
        ErrorKind::WrongType(b'I')
    );
    assert_eq!(
        decode_rules(&vec![0; MAX_DATAGRAM + 1]).unwrap_err().kind,
        ErrorKind::TooLarge
    );
    let mut count = b"\xff\xff\xff\xffE".to_vec();
    count.extend(((MAX_RULES + 1) as u16).to_le_bytes());
    assert_eq!(
        decode_rules(&count).unwrap_err().kind,
        ErrorKind::TooManyRules
    );
    let mut field = b"\xff\xff\xff\xffE\x01\0".to_vec();
    field.extend(vec![b'a'; MAX_STRING + 1]);
    assert_eq!(
        decode_rules(&field).unwrap_err().kind,
        ErrorKind::FieldTooLong
    );
    let rules = Rules {
        entries: vec![Rule {
            key: b"nul\0key".to_vec(),
            value: vec![],
        }],
    };
    assert_eq!(
        encode_rules(&rules).unwrap_err().kind,
        ErrorKind::NulInField
    );
    assert_eq!(
        decode_dayz_v2(&rules).unwrap_err().kind,
        ErrorKind::NulInField
    );
    let rules = Rules {
        entries: vec![
            Rule {
                key: vec![b'a'; MAX_STRING],
                value: vec![b'b'; MAX_STRING]
            };
            9
        ],
    };
    assert_eq!(encode_rules(&rules).unwrap_err().kind, ErrorKind::TooLarge);
}

#[test]
fn pages_reorder_and_escape_pairs_can_span_carriers() {
    let mut rules = pages(&native_payload(), 1);
    rules.entries.reverse();
    let metadata = decode_dayz_v2(&rules).unwrap();
    assert_eq!(metadata.signatures, ["dayz"]);
    let duplicate = rules.entries[0].clone();
    rules.entries.push(duplicate);
    assert_eq!(decode_dayz_v2(&rules).unwrap(), metadata);
    let mut no_description = native_payload();
    no_description.pop();
    assert_eq!(
        decode_dayz_v2(&pages(&no_description, 124))
            .unwrap()
            .description,
        None
    );
}

#[test]
fn missing_conflicting_inconsistent_and_malformed_pages_are_errors() {
    assert_eq!(
        decode_dayz_v2(&Rules { entries: vec![] }).unwrap_err().kind,
        ErrorKind::MissingPages
    );
    let mut rules = pages(&native_payload(), 3);
    rules.entries.remove(1);
    assert_eq!(
        decode_dayz_v2(&rules).unwrap_err().kind,
        ErrorKind::MissingPage(2)
    );
    let mut rules = pages(&native_payload(), 124);
    let mut duplicate = rules.entries[0].clone();
    duplicate.value.push(2);
    rules.entries.push(duplicate);
    assert_eq!(
        decode_dayz_v2(&rules).unwrap_err().kind,
        ErrorKind::ConflictingPage(1)
    );
    let mut rules = pages(&native_payload(), 3);
    rules.entries[1].key[1] += 1;
    assert_eq!(
        decode_dayz_v2(&rules).unwrap_err().kind,
        ErrorKind::PageMetadata
    );
    for value in [vec![1], vec![1, 4]] {
        let rules = Rules {
            entries: vec![Rule {
                key: vec![1, 1],
                value,
            }],
        };
        assert_eq!(
            decode_dayz_v2(&rules).unwrap_err().kind,
            ErrorKind::BadEscape
        );
    }
}

#[test]
fn synthetic_mod_ids_and_names_preserve_width_and_utf8() {
    for (width, id) in [(1, 255_u64), (4, u32::MAX as u64), (8, u64::MAX)] {
        let mut payload = vec![2, 0, 0, 0, 1];
        payload.extend(0x12345678_u32.to_le_bytes());
        payload.push(width);
        payload.extend(&id.to_le_bytes()[..width as usize]);
        let name = "test mü".as_bytes();
        payload.push(name.len() as u8);
        payload.extend(name);
        payload.push(0); // no signatures, absent description
        let metadata = decode_dayz_v2(&pages(&payload, 5)).unwrap();
        assert_eq!(metadata.mods.len(), 1);
        assert_eq!(metadata.mods[0].hash, 0x12345678);
        assert_eq!(metadata.mods[0].id_width, width);
        assert_eq!(metadata.mods[0].workshop_id, id);
        assert_eq!(metadata.mods[0].name, "test mü");
    }
}

#[test]
fn unsupported_layouts_invalid_text_and_extra_payload_are_not_silent() {
    let mut payload = native_payload();
    payload[0] = 3;
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::UnsupportedVersion(3)
    );
    payload = native_payload();
    payload[1] = 0x10;
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::UnsupportedFlags(0x10)
    );
    payload = native_payload();
    payload[2] = 0x08;
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::UnsupportedDlc(0x08)
    );
    payload = vec![2, 0, 0, 0, 1, 0, 0, 0, 0, 19];
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::UnsupportedIdWidth(3)
    );
    payload = native_payload();
    payload[7] = 255;
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::InvalidUtf8
    );
    payload = native_payload();
    payload.push(3);
    assert_eq!(
        decode_dayz_v2(&pages(&payload, 124)).unwrap_err().kind,
        ErrorKind::TrailingData
    );
}

#[test]
fn version1_flags_dlc_hashes_and_mod_flags_nibble_decode() {
    // Version 1, global_flags = 0x04 (ExpansionTerrain), dlc_mask = 0x03 (2 x u32 LE hashes),
    // 1 mod with packed byte = 0x18 (mod_flags = 1 OptionalDLC, id_width = 8).
    let mut payload = vec![
        1,
        FLAG_EXPANSION_TERRAIN,
        0x03,
        0x00,
    ];
    payload.extend(0xAABB_CCDD_u32.to_le_bytes());
    payload.extend(0x1122_3344_u32.to_le_bytes());
    payload.push(1); // 1 mod
    payload.extend(0xCAFE_BABE_u32.to_le_bytes());
    payload.push((MOD_FLAG_OPTIONAL_DLC << 4) | 8);
    payload.extend(1559212036_u64.to_le_bytes());
    payload.push(3);
    payload.extend(b"@CF");
    payload.push(1); // 1 sig
    payload.push(2);
    payload.extend(b"cf");

    let meta = decode_dayz_v2(&pages(&payload, 124)).unwrap();
    assert_eq!(meta.version, 1);
    assert_eq!(meta.flags, FLAG_EXPANSION_TERRAIN);
    assert_eq!(meta.dlc_mask, 0x03);
    assert_eq!(meta.dlc_hashes, vec![0xAABB_CCDD, 0x1122_3344]);
    assert_eq!(meta.mods.len(), 1);
    assert_eq!(meta.mods[0].flags, MOD_FLAG_OPTIONAL_DLC);
    assert_eq!(meta.mods[0].id_width, 8);
    assert_eq!(meta.mods[0].workshop_id, 1559212036);
    assert_eq!(meta.signatures, vec!["cf"]);
    assert_eq!(meta.description, None);

    // 65 pages exceeds SteamLayerWrap 64-slot limit and must fail PageMetadata.
    let too_many_pages = Rules {
        entries: (1..=65)
            .map(|i| Rule {
                key: vec![i, 65],
                value: vec![2],
            })
            .collect(),
    };
    assert_eq!(
        decode_dayz_v2(&too_many_pages).unwrap_err().kind,
        ErrorKind::PageMetadata
    );
}

#[test]
fn incomplete_browser_payloads_fail_except_the_optional_description_boundary() {
    let payload = native_payload();
    for length in 1..payload.len() - 1 {
        assert!(
            decode_dayz_v2(&pages(&payload[..length], 124)).is_err(),
            "accepted {length}"
        );
    }
    assert!(decode_dayz_v2(&pages(&payload[..payload.len() - 1], 124)).is_ok());
}
