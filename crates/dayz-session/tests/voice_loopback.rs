//! Exercise the inner VoN frames on actual local sockets, without any retail assets.
use dayz_session::von::{
    VoiceDevice, VonChannel, VonClientVoiceData, VonOpcode, VonRelayEngine, VonVoiceFrame,
    VonWirePacket,
};
use std::{net::UdpSocket, time::Duration};

fn socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
}

#[test]
fn udp_speech_preserves_opus_and_selects_only_authorized_listeners() {
    use VoiceDevice::{Megaphone, Radio};
    let server = socket();
    let peers = [socket(), socket(), socket(), socket()];
    let mut relay = VonRelayEngine::default();
    for (id, x) in [0., 10., 100., 500.].into_iter().enumerate() {
        relay.register_peer(id as u32 + 1, [x, 0., 0.]);
    }
    let opus = [0xf8, 0xff, 0xfe]; // Opus silence
    let mut body = vec![0; 20];
    body.extend(5f32.to_le_bytes());
    body.extend(opus);
    let mut client_wire = Vec::new();
    VonWirePacket {
        dpnid: 1,
        opcode: VonOpcode::VoiceData,
        body: &body,
    }
    .encode_into(&mut client_wire)
    .unwrap();
    let mut recipients = Vec::new();
    let mut forwarded = Vec::new();
    for (seq, (sender, expected)) in [
        (VoiceDevice::None, vec![2]),
        (Radio(3), vec![2, 4]),
        (Megaphone, vec![2, 3]),
    ]
    .into_iter()
    .enumerate()
    {
        peers[0]
            .send_to(&client_wire, server.local_addr().unwrap())
            .unwrap();
        let mut buf = [0u8; 256];
        let (n, addr) = server.recv_from(&mut buf).unwrap();
        assert_eq!(addr, peers[0].local_addr().unwrap());
        let packet = VonClientVoiceData::decode(&buf[..n]).unwrap();
        let frame = VonVoiceFrame::new(
            packet.dpnid,
            VonChannel::Direct,
            seq as u32,
            20,
            packet.opus_payload,
        );
        relay.route_speech(
            &frame,
            seq as u64,
            1,
            sender,
            |id| Some(if id == 4 { Radio(3) } else { Radio(2) }),
            &mut recipients,
        );
        assert_eq!(recipients, expected);
        packet
            .encode_server_retransmit_into(0, 0, None, &mut forwarded)
            .unwrap();
        for &id in &recipients {
            let listener = &peers[id as usize - 1];
            server
                .send_to(&forwarded, listener.local_addr().unwrap())
                .unwrap();
            let mut rx = [0u8; 256];
            let (len, source) = listener.recv_from(&mut rx).unwrap();
            assert_eq!(source, server.local_addr().unwrap());
            let voice = VonWirePacket::decode(&rx[..len]).unwrap();
            assert_eq!(voice.dpnid, 1);
            assert_eq!(&voice.body[20..], &[0, 0xf8, 0xff, 0xfe]);
        }
    }
}
