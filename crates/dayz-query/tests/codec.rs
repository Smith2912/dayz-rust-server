use dayz_query::*;

const CAPTURES: [&[u8]; 2] = [
    include_bytes!("../fixtures/dayz130-fresh07-info.bin"),
    include_bytes!("../fixtures/dayz130-fresh08-info.bin"),
];
fn native_info() -> Box<Info> {
    let Reply::Info(info) = decode_reply(CAPTURES[0]).unwrap() else {
        panic!("expected metadata")
    };
    info
}
fn base_end(packet: &[u8]) -> usize {
    let marker = b"1.30.164200\0";
    packet
        .windows(marker.len())
        .position(|bytes| bytes == marker)
        .unwrap()
        + marker.len()
}

#[test]
fn two_original_server_captures_decode_and_reencode_byte_exactly() {
    for packet in CAPTURES {
        assert_eq!(packet.len(), 169);
        let reply = decode_reply(packet).unwrap();
        let Reply::Info(info) = &reply else {
            panic!("expected metadata")
        };
        assert_eq!(info.protocol, 17);
        assert_eq!(info.name, "Rust fresh reference");
        assert_eq!(info.map, "chernarusplus");
        assert_eq!(info.folder, "dayz");
        assert_eq!(info.version, "1.30.164200");
        assert_eq!(info.app_id, 0); // Preserve observed wire data, not 221100 truncated.
        assert_eq!(info.players, 0);
        assert_eq!(info.max_players, 2);
        assert!(info.password_protected);
        assert!(info.secure); // Advertised flag, not effective anti-cheat proof.
        let extra = info.extra.as_ref().unwrap();
        assert_eq!(extra.game_port, Some(29402));
        assert_eq!(extra.game_id, Some(221100));
        assert!(extra.steam_id.is_some());
        assert!(extra.keywords.as_ref().unwrap().contains("battleye"));
        assert_eq!(encode_reply(&reply).unwrap(), packet);
    }
}

#[test]
fn every_incomplete_capture_prefix_is_rejected_except_valid_optional_edf_boundary() {
    for packet in CAPTURES {
        let boundary = base_end(packet);
        for length in 0..packet.len() {
            if length == boundary {
                let Reply::Info(info) = decode_reply(&packet[..length]).unwrap() else {
                    panic!()
                };
                assert_eq!(info.extra, None);
            } else {
                assert!(
                    decode_reply(&packet[..length]).is_err(),
                    "accepted incomplete prefix {length}"
                );
            }
        }
    }
}

#[test]
fn rejects_unknown_flags_boolean_values_invalid_text_and_trailing_bytes() {
    let packet = CAPTURES[0];
    let mut mutated = packet.to_vec();
    mutated[base_end(packet)] = 0x02;
    assert_eq!(
        decode_reply(&mutated).unwrap_err().kind,
        ErrorKind::UnknownExtraFlags(0x02)
    );
    mutated = packet.to_vec();
    let flags = packet.windows(4).position(|b| b == b"dw\x01\x01").unwrap();
    mutated[flags + 2] = 2;
    assert_eq!(
        decode_reply(&mutated).unwrap_err().kind,
        ErrorKind::InvalidBoolean(2)
    );
    mutated = packet.to_vec();
    mutated[6] = 0xff;
    assert_eq!(
        decode_reply(&mutated).unwrap_err().kind,
        ErrorKind::InvalidUtf8
    );
    mutated = packet.to_vec();
    mutated.push(0);
    assert_eq!(
        decode_reply(&mutated).unwrap_err().kind,
        ErrorKind::TrailingData
    );
}

#[test]
fn absent_edf_and_present_zero_edf_remain_distinct() {
    let mut info = native_info();
    info.extra = None;
    let absent = encode_reply(&Reply::Info(info.clone())).unwrap();
    info.extra = Some(Extra::default());
    let present = encode_reply(&Reply::Info(info.clone())).unwrap();
    assert_eq!(&present[..present.len() - 1], absent);
    assert_eq!(present.last(), Some(&0));
    assert_eq!(decode_reply(&present).unwrap(), Reply::Info(info));
    let Reply::Info(decoded) = decode_reply(&absent).unwrap() else {
        panic!()
    };
    assert_eq!(decoded.extra, None);
}

#[test]
fn synthetic_all_optionals_preserve_utf8_and_full_width_identifiers() {
    let mut info = native_info();
    info.name = "Rüst test".into();
    info.extra = Some(Extra {
        game_port: Some(u16::MAX),
        steam_id: Some(u64::MAX),
        spectator: Some(Spectator {
            port: 27020,
            name: "spectator".into(),
        }),
        keywords: Some(String::new()),
        game_id: Some(1_u64 << 63),
    });
    let reply = Reply::Info(info);
    assert_eq!(decode_reply(&encode_reply(&reply).unwrap()).unwrap(), reply);
}

#[test]
fn opaque_challenge_and_request_envelopes_are_bounded_and_exact() {
    assert_eq!(
        INFO_REQUEST,
        include_bytes!("../fixtures/dayz130-info-request.bin")
    );
    // Synthetic: neither retained live INFO exchange required a challenge.
    let challenge = [0xff, 0, 0x81, 0x42];
    let reply = Reply::Challenge(challenge);
    let encoded = encode_reply(&reply).unwrap();
    assert_eq!(encoded, b"\xff\xff\xff\xffA\xff\0\x81B");
    assert_eq!(decode_reply(&encoded).unwrap(), reply);
    for length in 0..encoded.len() {
        assert!(decode_reply(&encoded[..length]).is_err());
    }
    let mut trailing = encoded.clone();
    trailing.push(0);
    assert_eq!(
        decode_reply(&trailing).unwrap_err().kind,
        ErrorKind::TrailingData
    );
    assert_eq!(info_request(None), INFO_REQUEST);
    assert_eq!(decode_info_request(INFO_REQUEST).unwrap(), None);
    let request = info_request(Some(challenge));
    assert_eq!(&request[..25], INFO_REQUEST);
    assert_eq!(decode_info_request(&request).unwrap(), Some(challenge));
    for length in 0..request.len() {
        if length != 25 {
            assert!(decode_info_request(&request[..length]).is_err());
        }
    }
    let mut invalid = request;
    invalid.push(0);
    assert!(decode_info_request(&invalid).is_err());
}

#[test]
fn unsupported_packet_layouts_and_resource_limits_fail_explicitly() {
    let mut variant = CAPTURES[0].to_vec();
    let app_offset = variant
        .windows(6)
        .position(|bytes| bytes == b"dayz\0\0")
        .unwrap()
        + 6;
    variant[app_offset..app_offset + 2].copy_from_slice(&2400_u16.to_le_bytes());
    assert_eq!(
        decode_reply(&variant).unwrap_err().kind,
        ErrorKind::UnsupportedAppLayout(2400)
    );
    assert_eq!(
        decode_reply(b"\xfe\xff\xff\xffI").unwrap_err().kind,
        ErrorKind::SplitPacketUnsupported
    );
    assert_eq!(
        decode_reply(b"\xff\xff\xff\xffm").unwrap_err().kind,
        ErrorKind::UnsupportedType(b'm')
    );
    assert_eq!(
        decode_reply(b"bad!!").unwrap_err().kind,
        ErrorKind::InvalidHeader
    );
    assert_eq!(
        decode_reply(&vec![0; MAX_DATAGRAM + 1]).unwrap_err().kind,
        ErrorKind::DatagramTooLarge
    );
    let mut unterminated = b"\xff\xff\xff\xffI\x11".to_vec();
    unterminated.extend_from_slice(b"no terminator");
    assert_eq!(
        decode_reply(&unterminated).unwrap_err().kind,
        ErrorKind::UnterminatedString
    );
    let mut too_long = b"\xff\xff\xff\xffI\x11".to_vec();
    too_long.extend(vec![b'a'; MAX_STRING + 1]);
    assert_eq!(
        decode_reply(&too_long).unwrap_err().kind,
        ErrorKind::StringTooLong
    );
    let mut info = native_info();
    info.name = "bad\0name".into();
    assert_eq!(
        encode_reply(&Reply::Info(info.clone())).unwrap_err().kind,
        ErrorKind::NulInString
    );
    info.name = "a".repeat(MAX_STRING);
    assert_eq!(
        decode_reply(&encode_reply(&Reply::Info(info.clone())).unwrap()).unwrap(),
        Reply::Info(info.clone())
    );
    info.name.push('a');
    assert_eq!(
        encode_reply(&Reply::Info(info.clone())).unwrap_err().kind,
        ErrorKind::StringTooLong
    );
    info.name = "valid".into();
    info.app_id = 2400;
    assert_eq!(
        encode_reply(&Reply::Info(info)).unwrap_err().kind,
        ErrorKind::UnsupportedAppLayout(2400)
    );
}
