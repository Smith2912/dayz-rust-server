use super::{
    MissionGuard, current_base_build,
    dedicated::{CtrlHandlerGuard, ctrl_c_requested},
    ensure_steam_app_id_env,
    journal::{EVENT_LIMIT, Event, emit_with_report, record},
    stage4::{Stage4Coordinator, drain_game_datagrams, pump_steam_auth},
    transport::{
        DIAGNOSTIC_NAME, DiagnosticServices, GAME_PORT, Io, LocalTransportAdmission,
        TRANSPORT_LEASE, TRANSPORT_PEERS, expire_diagnostic_transports, is_udp_conn_reset,
    },
};
use dayz_bootstrap::{
    owned_lifecycle::OwnedMissionLifecycle, server_runtime_windows::ServerRuntime,
};
use dayz_session::{
    handshake::{
        HandshakeOwner, WindowsHandshakeCrypto,
        manager_windows::{
            ControlValues, DisconnectCompletionOutcome, DisconnectSendResult, ManagerControl,
            WindowsInputManager,
        },
        server_input_windows::ServerInputRuntime,
        steam_auth_windows::SteamGameServerAuth,
    },
    outer_association::OuterAssociations,
};
use dayz_transport::{
    RawSendOutcome, WindowsReceiver, control_event_windows::OwnedControlEvent,
    peer_keys_windows::PeerKeyProvider, receive_crypto_windows::HashMode,
    rsa_public_windows::RsaBindingProvider,
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    error::Error,
    fs::File,
    io::{self, Read},
    net::UdpSocket,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

pub(super) fn observe(
    server_root: &Path,
    mission: OwnedMissionLifecycle,
    deadline: Instant,
    query_reference: &Path,
    report: &mut Option<File>,
    steam_auth_enabled: bool,
) -> Result<(), Box<dyn Error>> {
    let _ctrl_guard = CtrlHandlerGuard::install()?;
    let mut mission = MissionGuard(Some(mission));
    let mut events = Vec::new();
    events.try_reserve_exact(EVENT_LIMIT)?;
    let journal = Rc::new(RefCell::new(events));
    let mut steam_auth = if steam_auth_enabled {
        ensure_steam_app_id_env();
        let gs = SteamGameServerAuth::init(
            &server_root.join(dayz_session::handshake::steam_auth_windows::STEAM_LIBRARY),
            GAME_PORT,
            "1.30.164446",
        )?;
        record(
            &journal,
            Event {
                stage: "steam_gameserver_ready",
                length: 0,
                source: None,
                sha256: None,
                classification: Some(if gs.is_logged_on() {
                    "logged_on"
                } else {
                    "logon_pending"
                }),
                matched_header: None,
            },
        );
        Some(gs)
    } else {
        None
    };
    let mut steam_logged_on = steam_auth
        .as_ref()
        .is_some_and(SteamGameServerAuth::is_logged_on);
    let rsa_provider = RsaBindingProvider::new(1).map_err(|e| format!("RSA provider: {e:?}"))?;
    let (mut left, mut right) = (None, None);
    if rsa_provider.provision(&mut left, &mut right) != 0 {
        return Err("RSA provisioning unavailable".into());
    }
    let rsa = right.ok_or("RSA owner unavailable")?;
    let mut peers = PeerKeyProvider::new(TRANSPORT_PEERS, HashMode::Ephemeral)
        .map_err(|e| format!("peer provider: {e:?}"))?;
    let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
    let mut manager = WindowsInputManager::new(
        HandshakeOwner::new(TRANSPORT_PEERS, TRANSPORT_PEERS)
            .map_err(|e| format!("handshake owner: {e:?}"))?,
        OuterAssociations::new(256, TRANSPORT_PEERS)
            .map_err(|e| format!("outer associations: {e:?}"))?,
        ManagerControl {
            state: 0,
            flag: false,
            timer_bits: 0,
        },
        ControlValues {
            client: 0,
            server: 0,
        },
        OwnedControlEvent::new(false, false).map_err(|e| format!("control event: {e:?}"))?,
    );
    manager.set_steam_auth_enabled(steam_auth_enabled);
    let services =
        DiagnosticServices::new(journal.clone()).map_err(|e| format!("packet storage: {e:?}"))?;
    // Runtime review must bind this fixture to the matching native build.
    // Do not infer A2S version/app-ID from the executable file version.
    let mut reference = Vec::new();
    std::fs::File::open(query_reference)?
        .take(dayz_query::MAX_DATAGRAM as u64 + 1)
        .read_to_end(&mut reference)?;
    let query_reference_sha256 = format!("{:x}", Sha256::digest(&reference));
    let dayz_query::Reply::Info(mut info) = dayz_query::decode_reply(&reference)? else {
        return Err("query reference must be an INFO response".into());
    };
    let reference_version = info.version.clone();
    if !current_base_build(&reference_version) {
        return Err(
            "query fixture does not identify the targeted base build; no listener started".into(),
        );
    }
    if !info.map.eq_ignore_ascii_case("chernarusplus") {
        return Err("query fixture map does not match the pinned Chernarus content".into());
    }
    info.name = DIAGNOSTIC_NAME.into();
    info.players = 0;
    info.max_players = 1;
    info.bots = 0;
    info.password_protected = false;
    info.secure = false;
    let extra = info.extra.get_or_insert_with(Default::default);
    extra.steam_id = None;
    extra.game_port = Some(GAME_PORT);
    let info = dayz_query::encode_reply(&dayz_query::Reply::Info(info))?;
    if Instant::now() >= deadline {
        return Err("startup exhausted the diagnostic time budget".into());
    }
    // Fixed private IPv4 endpoints; no wildcard or public binding mode exists.
    let query = UdpSocket::bind("127.0.0.1:29416")?;
    query.set_nonblocking(true)?;
    let game = UdpSocket::bind("127.0.0.1:29402")?;
    let input = ServerInputRuntime::new(
        Io {
            receiver: WindowsReceiver::from_socket(game)?,
            journal: journal.clone(),
            log_datagrams: true,
            von_bridge: None,
        },
        manager,
        LocalTransportAdmission::default(),
        services,
    );
    let mut server =
        match ServerRuntime::attach(mission.0.take().ok_or("mission owner missing")?, input) {
            Ok(server) => server,
            Err(mut owners) => {
                owners.input.stop();
                let _ = owners.mission.shutdown();
                drop(owners.input);
                return Err("controlled mission attachment refused".into());
            }
        };
    let mut stage4 = Stage4Coordinator::from_server_root(server_root);
    let mut expired_transports = 0;
    let run = (|| -> Result<(), Box<dyn Error>> {
        emit_with_report(
            &serde_json::json!({"mode":"diagnostic_observe", "diagnostic_input_ready":true,
            "game":"127.0.0.1:29402","query":"127.0.0.1:29416", "cooperative_deadline_includes_startup":true,
            "event_limit":EVENT_LIMIT, "admission_ready":false,"server_ready":false,
            "diagnostic_transport_lease_seconds":TRANSPORT_LEASE.as_secs(),
            "policy":"Rust diagnostic controls; native bindings and identity unqualified", "query_reference_sha256":query_reference_sha256, "query_reference_version":reference_version, "query_reference_cohort_binding":"runtime review required"}),
            report,
        )?;
        const MAX_QUERY_PER_TICK: usize = 64;
        const MAX_EXTRA_TIMERS_PER_TICK: usize = 64;
        const MAX_EXTRA_AUTH_PER_TICK: usize = 16;
        const MAX_EXTRA_DATAGRAMS_PER_TICK: usize = 256;
        let tick_budget = Duration::from_millis(10);
        let mut query_bytes = [0u8; 2048];
        let mut queue_failure_recorded = false;
        let mut retire_buf = Vec::with_capacity(8);
        while Instant::now() < deadline
            && journal.borrow().len() < EVENT_LIMIT
            && !ctrl_c_requested()
        {
            let tick_start = Instant::now();
            for _ in 0..MAX_QUERY_PER_TICK {
                if journal.borrow().len() >= EVENT_LIMIT {
                    break;
                }
                match query.recv_from(&mut query_bytes) {
                    Ok((length, source)) => {
                        let valid = source.ip().is_loopback()
                            && dayz_query::decode_info_request(&query_bytes[..length]).is_ok();
                        record(
                            &journal,
                            Event {
                                stage: "query_datagram",
                                length,
                                source: Some(source),
                                sha256: None,
                                matched_header: None,
                                classification: Some(if valid {
                                    "public_info_only"
                                } else {
                                    "unsupported_query"
                                }),
                            },
                        );
                        if valid {
                            let submitted = match query.send_to(&info, source) {
                                Ok(count) if count == info.len() => "local_submit_only",
                                Ok(_) => return Err("short query submission".into()),
                                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                                    "would_block"
                                }
                                Err(error) => return Err(error.into()),
                            };
                            record(
                                &journal,
                                Event {
                                    stage: "query_submission",
                                    length: info.len(),
                                    source: Some(source),
                                    sha256: None,
                                    classification: Some(submitted),
                                    matched_header: None,
                                },
                            );
                        }
                    }
                    Err(error)
                        if error.kind() == io::ErrorKind::WouldBlock || is_udp_conn_reset(&error) =>
                    {
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            if journal.borrow().len() >= EVENT_LIMIT {
                break;
            }
            expired_transports += expire_diagnostic_transports(&mut server, Instant::now());
            let now_us = server.elapsed_us();
            server
                .input_mut()
                .retire_inactive_sessions_into(now_us, 4, &mut retire_buf);
            for outcome in retire_buf.drain(..) {
                if let DisconnectCompletionOutcome::Retired { token, send_result } = outcome {
                    stage4.on_session_disconnected(token.session);
                    expired_transports += 1;
                    let (length, classification) = match send_result {
                        DisconnectSendResult::Dispatched { bytes } => (bytes, "dispatched"),
                        DisconnectSendResult::WouldBlock => (0, "would_block"),
                        DisconnectSendResult::SendFailed => (0, "send_failed"),
                    };
                    record(
                        &journal,
                        Event {
                            stage: "server_disconnect_completed",
                            length,
                            source: None,
                            sha256: None,
                            classification: Some(classification),
                            matched_header: None,
                        },
                    );
                }
            }
            if let Some(gs) = steam_auth.as_mut() {
                pump_steam_auth(
                    gs,
                    &mut steam_logged_on,
                    server.input_mut(),
                    &mut stage4,
                    &journal,
                );
            }
            let step = server
                .step(10, &mut crypto)
                .map_err(|e| format!("step: {e:?}"))?;
            if let Ok(Some(RawSendOutcome::Positive { bytes })) = step.channel_timers {
                record(
                    &journal,
                    Event {
                        stage: "channel_timer_output",
                        length: bytes,
                        source: None,
                        sha256: None,
                        classification: Some("local_positive"),
                        matched_header: None,
                    },
                );
            }
            match step.auth_queue {
                Ok(Some(RawSendOutcome::Positive { bytes })) => {
                    queue_failure_recorded = false;
                    record(
                        &journal,
                        Event {
                            stage: "auth_phase_queue_update",
                            length: bytes,
                            source: None,
                            sha256: None,
                            classification: Some("local_positive_no_admission"),
                            matched_header: None,
                        },
                    );
                    if let Some(gs) = steam_auth.as_mut() {
                        pump_steam_auth(
                            gs,
                            &mut steam_logged_on,
                            server.input_mut(),
                            &mut stage4,
                            &journal,
                        );
                    }
                    let (gs_steam_id, gs_secure) = steam_auth
                        .as_ref()
                        .map_or((0, false), |gs| (gs.steam_id(), gs.is_secure()));
                    for session in server.active_auth_sessions() {
                        match server.send_pending_player_login_for_session(
                            session,
                            gs_steam_id,
                            gs_secure,
                        ) {
                            Ok(Some(login_bytes)) => {
                                record(
                                    &journal,
                                    Event {
                                        stage: "player_login_sent",
                                        length: login_bytes,
                                        source: None,
                                        sha256: None,
                                        classification: Some("player_state_login_and_hostname"),
                                        matched_header: None,
                                    },
                                );
                            }
                            Ok(None) => {}
                            Err(_) => {
                                record(
                                    &journal,
                                    Event {
                                        stage: "player_login_failed",
                                        length: 0,
                                        source: None,
                                        sha256: None,
                                        classification: Some("send_failed"),
                                        matched_header: None,
                                    },
                                );
                            }
                        }
                    }
                }
                Err(_) if !queue_failure_recorded => {
                    queue_failure_recorded = true;
                    record(
                        &journal,
                        Event {
                            stage: "auth_phase_queue_update",
                            length: 0,
                            source: None,
                            sha256: None,
                            classification: Some("retry_or_failure_retained"),
                            matched_header: None,
                        },
                    );
                }
                _ => {}
            }
            if matches!(step.channel_timers, Ok(Some(_))) {
                for _ in 0..MAX_EXTRA_TIMERS_PER_TICK {
                    match server.process_channel_timers_once() {
                        Ok(Some(RawSendOutcome::Positive { bytes })) => {
                            record(
                                &journal,
                                Event {
                                    stage: "channel_timer_output",
                                    length: bytes,
                                    source: None,
                                    sha256: None,
                                    classification: Some("local_positive"),
                                    matched_header: None,
                                },
                            );
                        }
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            if matches!(step.auth_queue, Ok(Some(_))) {
                for _ in 0..MAX_EXTRA_AUTH_PER_TICK {
                    match server.process_auth_queue_once() {
                        Ok(Some(_)) => {}
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            let first_input = step.input.map_err(|_| "input stopped")?;
            let (_, disconnects) = drain_game_datagrams(
                &mut server,
                &mut stage4,
                &mut steam_auth,
                &mut crypto,
                &journal,
                first_input,
                MAX_EXTRA_DATAGRAMS_PER_TICK,
                true,
            )?;
            expired_transports += disconnects;
            if let Some(gs) = steam_auth.as_mut() {
                pump_steam_auth(
                    gs,
                    &mut steam_logged_on,
                    server.input_mut(),
                    &mut stage4,
                    &journal,
                );
            }
            stage4.tick_world(server.input_mut(), 10, &journal);
            for (steam_id, request_id) in server.drain_pending_steam_closures() {
                if let Some(gs) = steam_auth.as_mut() {
                    gs.end_auth_session(steam_id);
                }
                let _ = server.mark_provider_stream_closed(steam_id, request_id);
            }
            let sleep_for = tick_budget.saturating_sub(tick_start.elapsed());
            if !sleep_for.is_zero() {
                std::thread::sleep(sleep_for);
            }
        }
        Ok(())
    })();
    let mut stopped = server.shutdown();
    let committed_sessions: Vec<_> = stopped
        .input
        .admission_policy()
        .retained
        .iter()
        .flatten()
        .map(|entry| entry.admission.session)
        .collect();
    for session in committed_sessions {
        stage4.on_session_disconnected(session);
        stopped.input.disconnect(session);
    }
    for (steam_id, request_id) in stopped.input.drain_pending_steam_closures() {
        if let Some(gs) = steam_auth.as_mut() {
            gs.end_auth_session(steam_id);
        }
        let _ = stopped
            .input
            .mark_provider_stream_closed(steam_id, request_id);
    }
    drop(steam_auth);
    drop(stopped.input);
    drop(query);
    let report_result = emit_with_report(
        &serde_json::json!({"mode":"diagnostic_stopped", "mission":stopped.mission,
            "events":&*journal.borrow(),"admission_ready":false,"server_ready":false,
            "diagnostic_expired_transports":expired_transports,
            "cleanup":"owned socket drops requested; parent must prove process/endpoint closure"}),
        report,
    );
    match (run, report_result) {
        (Err(error), Err(report_error)) => {
            Err(format!("{error}; final report failed: {report_error}").into())
        }
        (Err(error), _) => Err(error),
        (_, Err(error)) => Err(error.into()),
        (Ok(()), Ok(())) => Ok(()),
    }
}
