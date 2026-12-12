use dayz_session::handshake::{
    InputError, PendingDispatchError,
    manager_windows::{
        JoinRequestError, ManagerCause, ManagerError, ManagerPhase, MatchedControlDisposition,
        MatchedControlHeader, ServiceKind,
    },
    miss_admission::MissFailure,
    post_ccca_wire::SegmentedMessageSummary,
};
use dayz_transport::RawSendOutcome;
use serde::Serialize;
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self, Write},
    net::{SocketAddr, SocketAddrV4},
    path::Path,
    rc::Rc,
};

pub(super) const EVENT_LIMIT: usize = 256;
pub(super) const MAX_REPORT: u64 = 1024 * 1024;

#[derive(Serialize)]
pub(super) struct Event {
    pub stage: &'static str,
    pub length: usize,
    pub source: Option<SocketAddr>,
    pub sha256: Option<String>,
    pub classification: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_header: Option<serde_json::Value>,
}

pub(super) type Journal = Rc<RefCell<Vec<Event>>>;

pub(super) fn emit(value: &impl Serialize) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    writeln!(stdout)?;
    stdout.flush()
}

pub(super) fn open_report(path: Option<&Path>) -> io::Result<Option<File>> {
    path.map(|path| OpenOptions::new().write(true).create_new(true).open(path))
        .transpose()
}

pub(super) fn write_report(value: &impl Serialize, file: &mut File) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    bytes.push(b'\n');
    if file
        .metadata()?
        .len()
        .checked_add(bytes.len() as u64)
        .is_none_or(|n| n > MAX_REPORT)
    {
        return Err(io::Error::other("private diagnostic report exceeds 1 MiB"));
    }
    file.write_all(&bytes)?;
    file.flush()
}

pub(super) fn emit_with_report(value: &impl Serialize, report: &mut Option<File>) -> io::Result<()> {
    let value = diagnostic_record(value)?;
    if let Some(file) = report {
        write_report(&value, file)?;
    }
    emit(&value)
}

pub(super) fn diagnostic_record(value: &impl Serialize) -> io::Result<serde_json::Value> {
    let mut value = serde_json::to_value(value).map_err(io::Error::other)?;
    value
        .as_object_mut()
        .ok_or_else(|| io::Error::other("diagnostic record must be an object"))?
        .insert("process_id".into(), serde_json::json!(std::process::id()));
    Ok(value)
}

pub(super) fn record(journal: &Journal, event: Event) {
    let mut events = journal.borrow_mut();
    // A blocked queue send is retried every step. Keep the first receipt
    // without letting identical 74-byte attempts exhaust the run limit.
    if event.stage == "game_reply_submission"
        && event.length == 74
        && matches!(event.classification, Some("would_block" | "send_error"))
        && events.iter().any(|prior| {
            prior.stage == event.stage
                && prior.length == event.length
                && prior.source == event.source
                && prior.classification == event.classification
        })
    {
        return;
    }
    if events.len() < EVENT_LIMIT {
        events.push(event);
    }
}

pub(super) fn matched_header_json(header: &MatchedControlHeader) -> serde_json::Value {
    serde_json::json!({
        "flags": header.flags,
        "sequence": header.sequence,
        "acknowledgment": header.acknowledgment,
        "history": header.history,
        "history_width": header.history_width(),
        "sideband": header.sideband,
        "payload_length": header.payload_length,
    })
}

pub(super) fn matched_control_event(
    source: SocketAddrV4,
    header: MatchedControlHeader,
    disposition: MatchedControlDisposition,
    reply: Option<RawSendOutcome>,
) -> Event {
    let classification = match (disposition, reply) {
        (MatchedControlDisposition::DuplicateOrBelowFloorDropped, _) => {
            "duplicate_or_below_floor_dropped"
        }
        (MatchedControlDisposition::BypassControlDropped, _) => "bypass_control_dropped",
        (MatchedControlDisposition::ChannelStateUpdated, _) => "channel_state_updated",
        (MatchedControlDisposition::RttEchoReplied, Some(RawSendOutcome::Positive { .. })) => {
            "rtt_echo_replied"
        }
        (MatchedControlDisposition::RttEchoReplied, _) => "rtt_echo_reply_incomplete",
    };
    Event {
        stage: "pending_join_matched_control",
        length: 24 + header.payload_length,
        source: Some(source.into()),
        sha256: None,
        classification: Some(classification),
        matched_header: Some(matched_header_json(&header)),
    }
}

pub(super) fn client_disconnect_event(source: SocketAddrV4, close_flag: u8) -> Event {
    Event {
        stage: "pending_join_client_disconnect",
        length: 0,
        source: Some(source.into()),
        sha256: None,
        classification: Some(if close_flag == 0 {
            "destroy_player_no_close"
        } else {
            "destroy_player_close"
        }),
        matched_header: None,
    }
}

pub(super) fn segmented_data_event(source: SocketAddrV4, summary: SegmentedMessageSummary) -> Event {
    Event {
        stage: "pending_join_segmented_data",
        length: summary.completed_compressed_len.unwrap_or(0) as usize,
        source: Some(source.into()),
        sha256: None,
        classification: Some(summary.diagnostic_classification()),
        matched_header: None,
    }
}

// A reached boundary is not necessarily the operation that failed. In
// particular, service rejection occurs after the envelope decision.
pub(super) fn manager_failure_event<N, R>(error: &ManagerError<N, R, &'static str>) -> Event {
    let (stage, classification) = match &error.cause {
        ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
            MissFailure::Unavailable,
        ))) => ("fresh_peer_admission_failed", "admission_unavailable"),
        ManagerCause::JoinChallenge(_) => ("game_reply_failed", "join_challenge_failed"),
        ManagerCause::JoinReply(_) => ("game_reply_failed", "pending_join_reply_failed"),
        ManagerCause::JoinRequest(rejection) => {
            use JoinRequestError::*;
            let stage = match rejection {
                InvalidTicketFragment => "pending_join_ticket_rejected",
                SteamVerificationUnavailable => "pending_join_ticket_received",
                InvalidSegmentedData => "pending_join_segmented_rejected",
                _ => "diagnostic_join_rejected",
            };
            let classification = match rejection {
                InvalidPayload => "invalid_payload",
                Unprotected => "unprotected",
                InvalidFlags => "invalid_flags",
                PeerUnavailable => "peer_unavailable",
                ChallengeMissing => "challenge_missing",
                ChallengeExpired => "challenge_expired",
                ChallengeMismatch => "challenge_mismatch",
                TagMismatch => "tag_mismatch",
                SignGate => "sign_gate",
                IncompatibleBuild => "incompatible_build",
                AlreadyPending => "already_pending",
                AuthQueueFull => "auth_queue_full",
                LocalKeyUnavailable => "local_key_unavailable",
                ReplyPacketUnavailable => "reply_packet_unavailable",
                InvalidTicketFragment => "invalid_ticket_fragment",
                SteamVerificationUnavailable => "steam_verification_unavailable",
                UnsupportedExtendedAck => "unsupported_extended_ack",
                UnsupportedOrderedPayload => "unsupported_ordered_payload",
                InvalidSegmentedData => "invalid_segmented_data",
            };
            (stage, classification)
        }
        ManagerCause::Enumeration(_) => ("game_reply_failed", "enumeration_frame_failed"),
        ManagerCause::Service { kind, error } => (
            "processed_service_failed",
            match *error {
                "admission_and_game_services_unavailable" => {
                    "admission_and_game_services_unavailable"
                }
                "ccca_verification_unavailable" => "ccca_verification_unavailable",
                _ => match kind {
                    ServiceKind::Dispatch => "dispatch_service_failed",
                    ServiceKind::Alternate => "alternate_service_failed",
                },
            },
        ),
        _ => (
            "manager_unavailable",
            match error.phase {
                ManagerPhase::InputAttempt => "input_attempt_failed",
                ManagerPhase::InputReturned => "input_returned_failed",
                ManagerPhase::EstablishedControlApplied => "established_control_applied",
                ManagerPhase::ManagerControlPublished => "manager_control_published",
                ManagerPhase::TimerPublished => "timer_published",
                ManagerPhase::WrapperReady => "wrapper_ready_failed",
                ManagerPhase::EnvelopeChecked => "envelope_checked_failed",
            },
        ),
    };
    Event {
        stage,
        length: 0,
        source: Some(error.source.into()),
        sha256: None,
        classification: Some(classification),
        matched_header: None,
    }
}
