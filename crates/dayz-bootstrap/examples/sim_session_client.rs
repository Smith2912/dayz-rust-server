//! Simulated loopback DayZ client driver for end-to-end server transfer verification.
//!
//! Connects `M` simulated clients over real loopback UDP to a running `dayz-server`
//! instance using the full encrypted handshake (RSA + AES-CTR + HMAC-SHA256 + CRC-32),
//! Steam auth ticket fragment, Stage 4/5 admission (`CreateIdentity` -> `ClientState(4..9)`
//! -> `LoginData`), encrypted movement inputs (`UpdateNetworkInputActions(9)`),
//! real decryption/decoding of server replication messages, and explicit reliable ACKs
//! so server queue drainage can be verified end-to-end.

use dayz_session::handshake::{
    HandshakeOwner, NewStateOne,
    manager_windows::{
        FLAG_CHANNEL_CONTROL, FLAG_RELIABLE, FLAG_URGENT, MatchedControlHeader,
    },
    post_ccca_wire::{
        ClientStateMessage, CreateIdentityMessage, LoginDataMessage, ZeroizingTicket,
        decode_uleb128,
    },
};
use dayz_transport::{
    handshake_record::{PendingSelector, RecordMetadata},
    peer_keys_windows::{OwnedPeerKey, PeerKeyProvider},
    processed_hash::processed_output_hash,
    receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
    state_one_windows::WindowsStateOneBackend,
};
use dayz_world::replication_wire::{
    InputU8Sample, NetworkInputChunk, NetworkInputData, ReplicationMessage,
    UpdateNetworkInputActionsMsg, decode_message_packet,
};
use serde::Serialize;
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

const JOIN_MIN_WORD_E5: u32 = 130;
const JOIN_MAX_WORD_E9: u32 = 130;
const JOIN_REQUIRED_BUILD: u32 = 164_446;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientPhase {
    AwaitStateOneReply,
    AwaitStateThreeReply,
    AwaitChallenge,
    AwaitCccaAck,
    AwaitLoginPrompt,
    AwaitIdentityEcho,
    AwaitLoginPreload,
    AwaitSpawn,
    InGame,
}

#[derive(Default)]
struct ClientStats {
    datagrams_received: u64,
    bytes_received: u64,
    datagrams_sent: u64,
    acks_sent: u64,
    inputs_sent: u64,
    replication_messages_decoded: u64,
    create_player_decoded: u64,
    update_player_decoded: u64,
    world_create_decoded: u64,
    creature_update_decoded: u64,
    other_game_messages_decoded: u64,
    decrypt_errors: u64,
    checksum_errors: u64,
}

struct SimClient {
    idx: usize,
    dpnid: i32,
    steam_id: u64,
    uid: String,
    name: String,
    server_addr: SocketAddr,
    socket: UdpSocket,
    rsa_provider: RsaBindingProvider,
    peers: PeerKeyProvider,
    handshake: HandshakeOwner<OwnedPeerKey>,
    cid: dayz_session::SessionId,
    phase: ClientPhase,
    phase_entered_at: Instant,
    last_send_at: Instant,
    last_input_at: Instant,
    last_ack_at: Instant,
    unacked_rx_count: u32,
    tx_seq: u32,
    input_ts: u32,
    ack_highest: u32,
    ack_bitmap: u64,
    stats: ClientStats,
}

impl SimClient {
    fn connect(idx: usize, server_addr: SocketAddr) -> Result<Self, String> {
        let rsa_provider = RsaBindingProvider::new(2).map_err(|e| format!("rsa provider: {e:?}"))?;
        let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral)
            .map_err(|e| format!("peer keys: {e:?}"))?;
        let mut handshake = HandshakeOwner::new(1, 1).map_err(|e| format!("handshake: {e:?}"))?;
        let socket = UdpSocket::bind(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0))
            .map_err(|e| format!("bind client udp: {e}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("nonblocking: {e}"))?;

        let mut wire = [0u8; 2048];
        let mut size = wire.len() as u64;
        let cid = handshake
            .start_state_one(
                NewStateOne {
                    source: server_addr,
                    pending: PendingSelector(0),
                    metadata: RecordMetadata {
                        association: (idx as u32) + 1,
                        route: [0; 8],
                        auxiliary: [0; 8],
                    },
                },
                &mut WindowsStateOneBackend::new(&rsa_provider, &mut peers),
                &[],
                &mut wire,
                &mut size,
                &mut None,
            )
            .map_err(|e| format!("start_state_one: {e:?}"))?
            .session
            .ok_or_else(|| "start_state_one returned no session".to_owned())?;

        socket
            .send_to(&wire[..size as usize], server_addr)
            .map_err(|e| format!("send state_one: {e}"))?;

        let now = Instant::now();
        let steam_id = 76561198000010001_u64 + (idx as u64);
        let dpnid = 100 + (idx as i32);
        let mut stats = ClientStats::default();
        stats.datagrams_sent += 1;
        Ok(Self {
            idx,
            dpnid,
            steam_id,
            uid: format!("sim-uid-{steam_id}"),
            name: format!("SimPlayer{}", idx + 1),
            server_addr,
            socket,
            rsa_provider,
            peers,
            handshake,
            cid,
            phase: ClientPhase::AwaitStateOneReply,
            phase_entered_at: now,
            last_send_at: now,
            last_input_at: now,
            last_ack_at: now,
            unacked_rx_count: 0,
            tx_seq: 2,
            input_ts: 1,
            ack_highest: 0,
            ack_bitmap: 0,
            stats,
        })
    }

    fn record_rx_seq(&mut self, seq: u32) {
        if seq == 0 {
            return;
        }
        if self.ack_highest == 0 {
            self.ack_highest = seq;
            self.ack_bitmap = 1;
        } else {
            let diff = seq.wrapping_sub(self.ack_highest);
            if diff == 0 {
                self.ack_bitmap |= 1;
            } else if diff < (1 << 31) {
                if diff < 64 {
                    self.ack_bitmap = (self.ack_bitmap << diff) | 1;
                } else {
                    self.ack_bitmap = 1;
                }
                self.ack_highest = seq;
            } else {
                let dist = self.ack_highest.wrapping_sub(seq);
                if dist < 64 {
                    self.ack_bitmap |= 1u64 << dist;
                }
            }
        }
        self.unacked_rx_count = self.unacked_rx_count.saturating_add(1);
    }

    fn seal_and_send_raw(&mut self, flags: u16, seq: u32, payload: &[u8]) -> Result<(), String> {
        let plen = 24 + payload.len();
        let mut buf = [0u8; 2048];
        if plen + 48 > buf.len() {
            return Err(format!("payload too large: {}", payload.len()));
        }
        buf[0..2].copy_from_slice(&(plen as u16).to_le_bytes());
        buf[2..4].copy_from_slice(&flags.to_le_bytes());
        buf[8..12].copy_from_slice(&seq.to_le_bytes());
        buf[12..16].copy_from_slice(&self.ack_highest.to_le_bytes());
        buf[16..24].copy_from_slice(&self.ack_bitmap.to_le_bytes());
        buf[24..plen].copy_from_slice(payload);
        let h = processed_output_hash(&buf[..plen], 0);
        buf[4..8].copy_from_slice(&h.to_le_bytes());
        buf[plen..plen + 2].copy_from_slice(&[0x40 | ((plen >> 8) as u8), (plen & 0xff) as u8]);

        let mut count = (plen + 2) as u64;
        let cap = buf.len() as u64;
        self.handshake
            .transform_local_output(self.cid, &mut buf, &mut count, cap)
            .map_err(|e| format!("transform_local_output: {e:?}"))?;
        self.socket
            .send_to(&buf[..count as usize], self.server_addr)
            .map_err(|e| format!("udp send_to: {e}"))?;
        self.stats.datagrams_sent += 1;
        self.last_send_at = Instant::now();
        if self.ack_highest != 0 {
            self.unacked_rx_count = 0;
            self.last_ack_at = self.last_send_at;
        }
        Ok(())
    }

    fn send_reliable_game(&mut self, payload: &[u8]) -> Result<(), String> {
        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1).max(2);
        self.seal_and_send_raw(FLAG_RELIABLE | FLAG_URGENT | 1, seq, payload)
    }

    fn send_control_ack(&mut self) -> Result<(), String> {
        if self.ack_highest == 0 {
            return Ok(());
        }
        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1).max(2);
        self.seal_and_send_raw(FLAG_CHANNEL_CONTROL | 1, seq, &[])?;
        self.stats.acks_sent += 1;
        Ok(())
    }

    fn send_challenge_probe(&mut self) -> Result<(), String> {
        let mut payload = [0u8; 12];
        payload[0..4].copy_from_slice(&0xbbba_1564_u32.to_le_bytes());
        payload[4..8].copy_from_slice(b"DayZ");
        self.seal_and_send_raw(1, 0, &payload)
    }

    fn send_ccca_join(&mut self, challenge: u32) -> Result<(), String> {
        let mut payload = [0u8; 0x105];
        payload[0..4].copy_from_slice(&0xccca_5e62_u32.to_le_bytes());
        payload[4..8].copy_from_slice(b"DayZ");
        payload[0xe5..0xe9].copy_from_slice(&JOIN_MIN_WORD_E5.to_le_bytes());
        payload[0xe9..0xed].copy_from_slice(&JOIN_MAX_WORD_E9.to_le_bytes());
        payload[0xf5..0xf9].copy_from_slice(&JOIN_REQUIRED_BUILD.to_le_bytes());
        payload[0xfb..0xff].copy_from_slice(&20_u32.to_le_bytes());
        payload[0x101..0x105].copy_from_slice(&challenge.to_le_bytes());
        self.seal_and_send_raw(1, 0, &payload)
    }

    fn send_steam_ticket_and_identity(&mut self) -> Result<(), String> {
        let aux = format!("{}\0", self.steam_id);
        let secret = b"LOOPBACK_SIM_CLIENT_TICKET";
        let mut rec = Vec::with_capacity(8 + aux.len() + secret.len());
        rec.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        rec.extend_from_slice(aux.as_bytes());
        rec.extend_from_slice(&(secret.len() as u32).to_le_bytes());
        rec.extend_from_slice(secret);

        let mut ticket_frag = Vec::with_capacity(16 + rec.len());
        ticket_frag.extend_from_slice(&0x0E55_B00B_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&0u32.to_le_bytes());
        ticket_frag.extend_from_slice(&(rec.len() as u32).to_le_bytes());
        ticket_frag.extend_from_slice(&0xFFFF_FFFF_u32.to_le_bytes());
        ticket_frag.extend_from_slice(&rec);

        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1).max(2);
        self.seal_and_send_raw(FLAG_URGENT | 1, seq, &ticket_frag)?;

        let ci = CreateIdentityMessage {
            dpnid: self.dpnid,
            playerid: self.dpnid,
            steam_id: self.steam_id,
            steam_session_ticket: ZeroizingTicket::new(secret.to_vec()),
            id: self.uid.clone(),
            plain_id: self.uid.clone(),
            name: self.name.clone(),
            plain_name: self.name.clone(),
            face: "SurvivorM_Mirek".into(),
            speaker: "Male01".into(),
            pitch: 1.0,
            fullname: self.name.clone(),
            files_count: 1,
            client_state: 3,
            version: JOIN_MIN_WORD_E5,
            build: JOIN_REQUIRED_BUILD,
        };
        let encoded = ci.encode().map_err(|e| format!("encode CreateIdentity: {e:?}"))?;
        self.send_reliable_game(&encoded)
    }

    fn send_client_states_4_to_6(&mut self) -> Result<(), String> {
        for s in [4u32, 5, 6] {
            let pkt = ClientStateMessage { client_state: s }.encode();
            self.send_reliable_game(&pkt)?;
        }
        Ok(())
    }

    fn send_login_data(&mut self) -> Result<(), String> {
        let cs7 = ClientStateMessage { client_state: 7 }.encode();
        self.send_reliable_game(&cs7)?;
        let ld = LoginDataMessage {
            params: vec![1, 2, 3],
        }
        .encode()
        .map_err(|e| format!("encode LoginData: {e:?}"))?;
        self.send_reliable_game(&ld)
    }

    fn send_enter_world(&mut self) -> Result<(), String> {
        let cs9 = ClientStateMessage { client_state: 9 }.encode();
        self.send_reliable_game(&cs9)
    }

    fn send_movement_input(&mut self) -> Result<(), String> {
        let ts = self.input_ts;
        self.input_ts = self.input_ts.wrapping_add(1);
        let msg = ReplicationMessage::UpdateNetworkInputActions(UpdateNetworkInputActionsMsg {
            input_data: NetworkInputData {
                frame_or_timestamp: ts,
                chunks: vec![NetworkInputChunk {
                    chunk_id: 0,
                    bit_001: Some(vec![InputU8Sample {
                        id: 0,
                        value_q: if (ts + self.idx as u32) % 2 == 0 {
                            200
                        } else {
                            160
                        },
                    }]),
                    bit_002: None,
                    bit_004: None,
                    bit_040: None,
                    bit_080: None,
                    bit_200: None,
                    bit_100: None,
                    bit_008: None,
                    bit_010: None,
                    bit_020: None,
                    bit_400: None,
                    bit_800: None,
                    bit_1000: None,
                    bit_2000: None,
                    bit_4000: None,
                }],
            },
            latest_move: Vec::new(),
        });
        let encoded = msg
            .encode_framed()
            .map_err(|e| format!("encode input: {e:?}"))?;
        let seq = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1).max(2);
        self.seal_and_send_raw(1, seq, &encoded)?;
        self.stats.inputs_sent += 1;
        self.last_input_at = Instant::now();
        Ok(())
    }

    fn classify_replication_msg(&mut self, msg: &ReplicationMessage) {
        self.stats.replication_messages_decoded += 1;
        match msg {
            ReplicationMessage::CreateDayZPlayer(_) => {
                self.stats.create_player_decoded += 1;
                if self.phase == ClientPhase::AwaitSpawn {
                    if self.send_enter_world().is_ok() {
                        self.phase = ClientPhase::InGame;
                        self.phase_entered_at = Instant::now();
                    }
                }
            }
            ReplicationMessage::SelectPlayer(_) => {
                if self.phase == ClientPhase::AwaitSpawn {
                    if self.send_enter_world().is_ok() {
                        self.phase = ClientPhase::InGame;
                        self.phase_entered_at = Instant::now();
                    }
                }
            }
            ReplicationMessage::UpdateDayZPlayer(_) => {
                self.stats.update_player_decoded += 1;
            }
            ReplicationMessage::CreateVehicle(_)
            | ReplicationMessage::CreateWeapon(_)
            | ReplicationMessage::CreateEntityAi(_)
            | ReplicationMessage::CreateDayZCreature(_)
            | ReplicationMessage::CreateCar(_)
            | ReplicationMessage::CreateBoat(_)
            | ReplicationMessage::CreateBuilding(_) => {
                self.stats.world_create_decoded += 1;
            }
            ReplicationMessage::UpdateDayZCreature(_)
            | ReplicationMessage::UpdateDayZCreatureAIIncremental(_)
            | ReplicationMessage::UpdatePositionVehicle(_) => {
                self.stats.creature_update_decoded += 1;
            }
            ReplicationMessage::MessagesBatch(inner) => {
                for item in inner {
                    self.classify_replication_msg(item);
                }
            }
            _ => {
                self.stats.other_game_messages_decoded += 1;
            }
        }
    }

    fn handle_decrypted_game_payload(&mut self, payload: &[u8]) -> Result<(), String> {
        if payload.is_empty() {
            return Ok(());
        }
        // Check Stage 4 message EIDs first to advance login state machine cleanly.
        let mut pos = 0usize;
        if let Ok(eid) = decode_uleb128(payload, &mut pos) {
            match (self.phase, eid) {
                (ClientPhase::AwaitIdentityEcho, 10 | 3) => {
                    self.send_client_states_4_to_6()?;
                    self.phase = ClientPhase::AwaitLoginPreload;
                    self.phase_entered_at = Instant::now();
                    self.stats.other_game_messages_decoded += 1;
                    return Ok(());
                }
                (ClientPhase::AwaitLoginPreload, 137 | 7 | 136 | 138) => {
                    self.send_login_data()?;
                    self.phase = ClientPhase::AwaitSpawn;
                    self.phase_entered_at = Instant::now();
                    self.stats.other_game_messages_decoded += 1;
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Ok(msgs) = decode_message_packet(payload) {
            for m in &msgs {
                self.classify_replication_msg(m);
            }
        } else {
            self.stats.other_game_messages_decoded += 1;
        }
        Ok(())
    }

    fn poll_rx(&mut self) -> Result<(), String> {
        let mut raw = [0u8; 2048];
        let mut dec = [0u8; 2048];
        for _ in 0..64 {
            let (n, _from) = match self.socket.recv_from(&mut raw) {
                Ok(v) => v,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => return Err(format!("recv_from: {e}")),
            };
            self.stats.datagrams_received += 1;
            self.stats.bytes_received += n as u64;

            match self.phase {
                ClientPhase::AwaitStateOneReply => {
                    let mut wire = [0u8; 2048];
                    let mut size = wire.len() as u64;
                    self.handshake
                        .process_state_one(
                            self.cid,
                            &mut WindowsStateOneBackend::new(&self.rsa_provider, &mut self.peers),
                            &raw[..n],
                            &mut wire,
                            &mut size,
                            &mut None,
                        )
                        .map_err(|e| format!("process_state_one: {e:?}"))?;
                    self.socket
                        .send_to(&wire[..size as usize], self.server_addr)
                        .map_err(|e| format!("send state_two: {e}"))?;
                    self.stats.datagrams_sent += 1;
                    self.phase = ClientPhase::AwaitStateThreeReply;
                    self.phase_entered_at = Instant::now();
                    continue;
                }
                ClientPhase::AwaitStateThreeReply => {
                    self.handshake
                        .process_state_three(self.cid, &raw[..n], &mut [], &mut 0, &mut None)
                        .map_err(|e| format!("process_state_three: {e:?}"))?;
                    self.send_challenge_probe()?;
                    self.phase = ClientPhase::AwaitChallenge;
                    self.phase_entered_at = Instant::now();
                    continue;
                }
                _ => {}
            }

            let mut used = dec.len() as u64;
            match self
                .handshake
                .receive_local(self.server_addr, &raw[..n], &mut dec, &mut used)
            {
                Ok(outcome) if outcome.transform_status == Some(0) => {}
                Ok(_) | Err(_) => {
                    self.stats.decrypt_errors += 1;
                    continue;
                }
            }
            let used_len = used as usize;
            if used_len < 24 {
                self.stats.decrypt_errors += 1;
                continue;
            }
            let declared = usize::from(u16::from_le_bytes([dec[0], dec[1]]));
            if declared < 24 || declared > used_len {
                self.stats.checksum_errors += 1;
                continue;
            }
            let frame = &dec[..declared];
            let expected_hash = u32::from_le_bytes(frame[4..8].try_into().unwrap());
            let mut verify_hdr = [0u8; 2048];
            verify_hdr[..declared].copy_from_slice(frame);
            verify_hdr[4..8].fill(0);
            if processed_output_hash(&verify_hdr[..declared], 0) != expected_hash {
                self.stats.checksum_errors += 1;
                continue;
            }

            let Some(hdr) = MatchedControlHeader::decode(frame) else {
                self.stats.checksum_errors += 1;
                continue;
            };
            if hdr.sequence != 0 {
                self.record_rx_seq(hdr.sequence);
            }
            let payload = &frame[24..];

            match self.phase {
                ClientPhase::AwaitChallenge => {
                    if payload.len() >= 8 {
                        let challenge = u32::from_le_bytes(payload[4..8].try_into().unwrap());
                        self.send_ccca_join(challenge)?;
                        self.phase = ClientPhase::AwaitCccaAck;
                        self.phase_entered_at = Instant::now();
                    }
                }
                ClientPhase::AwaitCccaAck => {
                    self.phase = ClientPhase::AwaitLoginPrompt;
                    self.phase_entered_at = Instant::now();
                }
                ClientPhase::AwaitLoginPrompt => {
                    // Server sends auth queue / PlayerLogin frame; reply with Steam ticket + CreateIdentity.
                    self.send_steam_ticket_and_identity()?;
                    self.phase = ClientPhase::AwaitIdentityEcho;
                    self.phase_entered_at = Instant::now();
                }
                ClientPhase::AwaitIdentityEcho
                | ClientPhase::AwaitLoginPreload
                | ClientPhase::AwaitSpawn
                | ClientPhase::InGame => {
                    if hdr.flags & FLAG_CHANNEL_CONTROL == 0 && !payload.is_empty() {
                        self.handle_decrypted_game_payload(payload)?;
                    }
                }
                ClientPhase::AwaitStateOneReply | ClientPhase::AwaitStateThreeReply => {}
            }
        }
        Ok(())
    }

    fn tick(&mut self, draining: bool) -> Result<(), String> {
        let now = Instant::now();
        // Progress login prompt if CCCA reply already included prompt or after brief wait.
        if self.phase == ClientPhase::AwaitLoginPrompt
            && now.duration_since(self.phase_entered_at) >= Duration::from_millis(80)
        {
            self.send_steam_ticket_and_identity()?;
            self.phase = ClientPhase::AwaitIdentityEcho;
            self.phase_entered_at = now;
        }
        if self.phase == ClientPhase::AwaitLoginPreload
            && now.duration_since(self.phase_entered_at) >= Duration::from_millis(120)
        {
            self.send_login_data()?;
            self.phase = ClientPhase::AwaitSpawn;
            self.phase_entered_at = now;
        }

        if self.phase == ClientPhase::InGame && !draining {
            if now.duration_since(self.last_input_at) >= Duration::from_millis(50) {
                self.send_movement_input()?;
            }
        }

        // Send explicit ACK control frame when unacked packets accumulated or during final drain.
        if self.ack_highest != 0
            && (self.unacked_rx_count >= 4
                || (draining && self.unacked_rx_count > 0)
                || (self.unacked_rx_count > 0
                    && now.duration_since(self.last_ack_at) >= Duration::from_millis(40))
                || (draining && now.duration_since(self.last_ack_at) >= Duration::from_millis(80)))
        {
            self.send_control_ack()?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct SimClientReport {
    server: String,
    clients_requested: usize,
    clients_connected: usize,
    clients_in_game: usize,
    datagrams_received: u64,
    bytes_received: u64,
    datagrams_sent: u64,
    acks_sent: u64,
    inputs_sent: u64,
    replication_messages_decoded: u64,
    create_player_decoded: u64,
    update_player_decoded: u64,
    world_create_decoded: u64,
    creature_update_decoded: u64,
    other_game_messages_decoded: u64,
    decrypt_errors: u64,
    checksum_errors: u64,
    wall_seconds: f64,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut server_str = "127.0.0.1:29402".to_owned();
    let mut num_clients = 4usize;
    let mut seconds = 3.0f64;
    let mut drain_ms = 500u64;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--server" => {
                i += 1;
                server_str = args[i].clone();
            }
            "--clients" => {
                i += 1;
                num_clients = args[i].parse().expect("valid --clients");
            }
            "--seconds" => {
                i += 1;
                seconds = args[i].parse().expect("valid --seconds");
            }
            "--drain-ms" => {
                i += 1;
                drain_ms = args[i].parse().expect("valid --drain-ms");
            }
            other => {
                if let Some(v) = other.strip_prefix("--server=") {
                    server_str = v.to_owned();
                } else if let Some(v) = other.strip_prefix("--clients=") {
                    num_clients = v.parse().expect("valid --clients");
                } else if let Some(v) = other.strip_prefix("--seconds=") {
                    seconds = v.parse().expect("valid --seconds");
                } else if let Some(v) = other.strip_prefix("--drain-ms=") {
                    drain_ms = v.parse().expect("valid --drain-ms");
                } else {
                    panic!("unknown arg: {other}");
                }
            }
        }
        i += 1;
    }

    let server_addr: SocketAddr = server_str.parse().expect("valid socket addr");
    let started = Instant::now();
    let mut clients: Vec<SimClient> = Vec::with_capacity(num_clients);

    // Connect clients with slight stagger so server processes handshakes cleanly.
    for idx in 0..num_clients {
        let mut connected = None;
        for _attempt in 0..4 {
            if let Ok(c) = SimClient::connect(idx, server_addr) {
                connected = Some(c);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(c) = connected {
            clients.push(c);
        }
        // Pump already-started clients while staggering.
        let stagger_until = Instant::now() + Duration::from_millis(25);
        while Instant::now() < stagger_until {
            for c in &mut clients {
                let _ = c.poll_rx();
                let _ = c.tick(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    let active_deadline = started + Duration::from_secs_f64(seconds.max(1.0));
    while Instant::now() < active_deadline {
        for c in &mut clients {
            let _ = c.poll_rx();
            let _ = c.tick(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    // Final ACK drain window: stop sending movement inputs, keep draining and explicitly ACKing
    // all remaining reliable server frames so `reliable_unacked_inflight` drains cleanly to 0.
    let drain_deadline = Instant::now() + Duration::from_millis(drain_ms);
    while Instant::now() < drain_deadline {
        for c in &mut clients {
            let _ = c.poll_rx();
            let _ = c.tick(true);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for c in &mut clients {
        let _ = c.poll_rx();
        let _ = c.send_control_ack();
    }
    // Give the server a brief moment to ingest the final ACK datagrams before exit.
    std::thread::sleep(Duration::from_millis(60));

    let mut report = SimClientReport {
        server: server_str,
        clients_requested: num_clients,
        clients_connected: clients.len(),
        clients_in_game: clients
            .iter()
            .filter(|c| c.phase == ClientPhase::InGame)
            .count(),
        datagrams_received: 0,
        bytes_received: 0,
        datagrams_sent: 0,
        acks_sent: 0,
        inputs_sent: 0,
        replication_messages_decoded: 0,
        create_player_decoded: 0,
        update_player_decoded: 0,
        world_create_decoded: 0,
        creature_update_decoded: 0,
        other_game_messages_decoded: 0,
        decrypt_errors: 0,
        checksum_errors: 0,
        wall_seconds: started.elapsed().as_secs_f64(),
    };
    for c in &clients {
        report.datagrams_received += c.stats.datagrams_received;
        report.bytes_received += c.stats.bytes_received;
        report.datagrams_sent += c.stats.datagrams_sent;
        report.acks_sent += c.stats.acks_sent;
        report.inputs_sent += c.stats.inputs_sent;
        report.replication_messages_decoded += c.stats.replication_messages_decoded;
        report.create_player_decoded += c.stats.create_player_decoded;
        report.update_player_decoded += c.stats.update_player_decoded;
        report.world_create_decoded += c.stats.world_create_decoded;
        report.creature_update_decoded += c.stats.creature_update_decoded;
        report.other_game_messages_decoded += c.stats.other_game_messages_decoded;
        report.decrypt_errors += c.stats.decrypt_errors;
        report.checksum_errors += c.stats.checksum_errors;
    }

    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if report.clients_in_game != report.clients_requested
        || report.replication_messages_decoded == 0
        || report.decrypt_errors > 0
        || report.checksum_errors > 0
    {
        std::process::exit(1);
    }
}
