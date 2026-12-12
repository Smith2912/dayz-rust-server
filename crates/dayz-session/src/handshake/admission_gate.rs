//! Fail-closed, single-owner admission gate for pending Steam and content verdicts.
//!
//! Enforces strict `(SessionId, local_key, expected_steam_id, PendingRequestId)`
//! correlation, single-use consumption, separate Steam and content/PBO verdicts,
//! revocation before retirement, and blocking replacement verifications while a
//! prior provider stream for the same SteamID is not proven closed.

use crate::SessionId;
use std::num::NonZeroU64;

/// Monotonic, non-zero identifier for one pending verification request.
/// Never reused within an `AdmissionGate` instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingRequestId(NonZeroU64);

impl PendingRequestId {
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Full Rust-owned correlation tuple bound to one active pending login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingAuthRequest {
    pub session: SessionId,
    pub local_key: u32,
    pub expected_steam_id: u64,
    pub request_id: PendingRequestId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamVerdict {
    Approved,
    Rejected { code: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentVerdict {
    Approved,
    Rejected { code: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamResultCorrelation {
    /// Provider callback/result proven to correspond to the full active request tuple.
    Correlated(PendingAuthRequest),
    /// Unattributed callback carrying only a SteamID (no session/generation, local key,
    /// or request ID). Must always be rejected and never assigned to a replacement session.
    SteamIdOnly { steam_id: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SteamVerdictEvent {
    pub correlation: SteamResultCorrelation,
    pub reported_steam_id: u64,
    pub verdict: SteamVerdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentVerdictEvent {
    pub session: SessionId,
    pub local_key: u32,
    pub expected_steam_id: u64,
    pub request_id: PendingRequestId,
    pub verdict: ContentVerdict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionOpenError {
    InvalidSteamId,
    SessionNotPending,
    NotInAuthPhase,
    RequestAlreadyPending,
    SteamIdVerificationInFlight,
    PriorProviderStreamUnclosed,
    CapacityExhausted,
    RequestIdExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionRejectReason {
    SteamIdOnlyUnattributed,
    UnknownOrStaleSession,
    RequestCancelled,
    LocalKeyMismatch,
    SteamIdMismatch,
    RequestIdMismatch,
    ProviderStreamClosed,
    DuplicateSteamVerdict,
    DuplicateContentVerdict,
    SteamVerdictMissing,
    ContentVerdictMissing,
    SteamDenied { code: u32 },
    ContentDenied { code: u32 },
    AlreadyAdmitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionProgress {
    AwaitingContent,
    AwaitingSteam,
    ReadyForAdmission(PendingAuthRequest),
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerdictState {
    Pending,
    Approved,
    Rejected { code: u32 },
}

#[derive(Debug, Clone, Copy)]
struct ActiveEntry {
    request: PendingAuthRequest,
    steam: VerdictState,
    content: VerdictState,
    cancelled: bool,
    provider_stream_closed: bool,
    admitted: bool,
}

impl ActiveEntry {
    fn progress(&self) -> AdmissionProgress {
        if matches!(self.steam, VerdictState::Rejected { .. })
            || matches!(self.content, VerdictState::Rejected { .. })
        {
            return AdmissionProgress::Denied;
        }
        match (self.steam, self.content) {
            (VerdictState::Approved, VerdictState::Approved) => {
                AdmissionProgress::ReadyForAdmission(self.request)
            }
            (VerdictState::Approved, VerdictState::Pending) => AdmissionProgress::AwaitingContent,
            (VerdictState::Pending, VerdictState::Approved) => AdmissionProgress::AwaitingSteam,
            (VerdictState::Pending, VerdictState::Pending) => AdmissionProgress::AwaitingSteam,
            _ => unreachable!("rejected states already handled"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnclosedStream {
    steam_id: u64,
    request_id: PendingRequestId,
    session: SessionId,
    local_key: u32,
}

/// Serialized, fail-closed admission state machine owned by the session manager.
pub struct AdmissionGate {
    next_request_id: Option<NonZeroU64>,
    active_capacity: usize,
    unclosed_capacity: usize,
    active: Vec<ActiveEntry>,
    unclosed_streams: Vec<UnclosedStream>,
}

impl AdmissionGate {
    pub fn new(active_capacity: usize, unclosed_capacity: usize) -> Self {
        let unclosed_capacity = unclosed_capacity.max(active_capacity);
        Self {
            next_request_id: NonZeroU64::new(1),
            active_capacity,
            unclosed_capacity,
            active: Vec::with_capacity(active_capacity),
            unclosed_streams: Vec::with_capacity(unclosed_capacity),
        }
    }

    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    pub fn unclosed_stream_len(&self) -> usize {
        self.unclosed_streams.len()
    }

    pub fn active_request(&self, session: SessionId) -> Option<PendingAuthRequest> {
        self.active
            .iter()
            .find(|entry| entry.request.session == session && !entry.cancelled)
            .map(|entry| entry.request)
    }

    pub fn active_request_for_steam_id(&self, steam_id: u64) -> Option<PendingAuthRequest> {
        self.active
            .iter()
            .find(|entry| entry.request.expected_steam_id == steam_id && !entry.cancelled)
            .map(|entry| entry.request)
    }

    pub fn unclosed_request_for_session(&self, session: SessionId) -> Option<PendingAuthRequest> {
        self.active
            .iter()
            .find(|entry| entry.request.session == session && !entry.provider_stream_closed)
            .map(|entry| entry.request)
    }

    pub fn has_unclosed_stream_for_steam_id(&self, steam_id: u64) -> bool {
        self.unclosed_streams
            .iter()
            .any(|stream| stream.steam_id == steam_id)
            || self.active.iter().any(|entry| {
                entry.request.expected_steam_id == steam_id && !entry.provider_stream_closed
            })
    }

    pub fn is_admitted(&self, session: SessionId) -> bool {
        self.active.iter().any(|entry| {
            entry.request.session == session
                && !entry.cancelled
                && entry.admitted
                && entry.steam == VerdictState::Approved
                && entry.content == VerdictState::Approved
        })
    }

    pub fn open_request(
        &mut self,
        session: SessionId,
        local_key: u32,
        expected_steam_id: u64,
    ) -> Result<PendingAuthRequest, AdmissionOpenError> {
        if expected_steam_id == 0 {
            return Err(AdmissionOpenError::InvalidSteamId);
        }
        if self
            .active
            .iter()
            .any(|entry| entry.request.session == session)
        {
            return Err(AdmissionOpenError::RequestAlreadyPending);
        }
        if let Some(existing) = self.active.iter().find(|entry| {
            entry.request.expected_steam_id == expected_steam_id
                && (!entry.cancelled || !entry.provider_stream_closed)
        }) {
            return Err(if existing.cancelled {
                AdmissionOpenError::PriorProviderStreamUnclosed
            } else {
                AdmissionOpenError::SteamIdVerificationInFlight
            });
        }
        if self
            .unclosed_streams
            .iter()
            .any(|stream| stream.steam_id == expected_steam_id)
        {
            return Err(AdmissionOpenError::PriorProviderStreamUnclosed);
        }
        if self.active.len() >= self.active_capacity {
            return Err(AdmissionOpenError::CapacityExhausted);
        }
        let open_active_streams = self
            .active
            .iter()
            .filter(|entry| !entry.provider_stream_closed)
            .count();
        if self.unclosed_streams.len() + open_active_streams >= self.unclosed_capacity {
            return Err(AdmissionOpenError::CapacityExhausted);
        }
        let raw_id = self
            .next_request_id
            .ok_or(AdmissionOpenError::RequestIdExhausted)?;
        self.next_request_id = raw_id.checked_add(1);
        let request = PendingAuthRequest {
            session,
            local_key,
            expected_steam_id,
            request_id: PendingRequestId(raw_id),
        };
        self.active.push(ActiveEntry {
            request,
            steam: VerdictState::Pending,
            content: VerdictState::Pending,
            cancelled: false,
            provider_stream_closed: false,
            admitted: false,
        });
        Ok(request)
    }

    pub fn apply_steam_verdict(
        &mut self,
        event: SteamVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        let origin = match event.correlation {
            SteamResultCorrelation::Correlated(origin) => origin,
            SteamResultCorrelation::SteamIdOnly { .. } => {
                return Err(AdmissionRejectReason::SteamIdOnlyUnattributed);
            }
        };
        let Some(entry) = self
            .active
            .iter_mut()
            .find(|entry| entry.request.session == origin.session)
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if entry.cancelled {
            return Err(AdmissionRejectReason::RequestCancelled);
        }
        if entry.request.local_key != origin.local_key {
            return Err(AdmissionRejectReason::LocalKeyMismatch);
        }
        if entry.request.expected_steam_id != origin.expected_steam_id
            || entry.request.expected_steam_id != event.reported_steam_id
        {
            return Err(AdmissionRejectReason::SteamIdMismatch);
        }
        if entry.request.request_id != origin.request_id {
            return Err(AdmissionRejectReason::RequestIdMismatch);
        }
        if entry.provider_stream_closed {
            return Err(AdmissionRejectReason::ProviderStreamClosed);
        }
        // Steam may revoke an open ticket after the initial approval. Only
        // the exact, still-open request above can revoke its authority.
        if entry.steam == VerdictState::Approved
            && let SteamVerdict::Rejected { code } = event.verdict
        {
            entry.steam = VerdictState::Rejected { code };
            entry.admitted = false;
            return Ok(AdmissionProgress::Denied);
        }
        if entry.admitted {
            return Err(AdmissionRejectReason::AlreadyAdmitted);
        }
        if entry.steam != VerdictState::Pending {
            return Err(AdmissionRejectReason::DuplicateSteamVerdict);
        }
        entry.steam = match event.verdict {
            SteamVerdict::Approved => VerdictState::Approved,
            SteamVerdict::Rejected { code } => VerdictState::Rejected { code },
        };
        Ok(entry.progress())
    }

    pub fn apply_content_verdict(
        &mut self,
        event: ContentVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        let Some(entry) = self
            .active
            .iter_mut()
            .find(|entry| entry.request.session == event.session)
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if entry.cancelled {
            return Err(AdmissionRejectReason::RequestCancelled);
        }
        if entry.admitted {
            return Err(AdmissionRejectReason::AlreadyAdmitted);
        }
        if entry.request.local_key != event.local_key {
            return Err(AdmissionRejectReason::LocalKeyMismatch);
        }
        if entry.request.expected_steam_id != event.expected_steam_id {
            return Err(AdmissionRejectReason::SteamIdMismatch);
        }
        if entry.request.request_id != event.request_id {
            return Err(AdmissionRejectReason::RequestIdMismatch);
        }
        if entry.content != VerdictState::Pending {
            return Err(AdmissionRejectReason::DuplicateContentVerdict);
        }
        entry.content = match event.verdict {
            ContentVerdict::Approved => VerdictState::Approved,
            ContentVerdict::Rejected { code } => VerdictState::Rejected { code },
        };
        Ok(entry.progress())
    }

    pub fn try_admit(
        &mut self,
        session: SessionId,
        local_key: u32,
    ) -> Result<PendingAuthRequest, AdmissionRejectReason> {
        let Some(entry) = self
            .active
            .iter_mut()
            .find(|entry| entry.request.session == session)
        else {
            return Err(AdmissionRejectReason::UnknownOrStaleSession);
        };
        if entry.cancelled {
            return Err(AdmissionRejectReason::RequestCancelled);
        }
        if entry.admitted {
            return Err(AdmissionRejectReason::AlreadyAdmitted);
        }
        if entry.request.local_key != local_key {
            return Err(AdmissionRejectReason::LocalKeyMismatch);
        }
        match entry.steam {
            VerdictState::Pending => return Err(AdmissionRejectReason::SteamVerdictMissing),
            VerdictState::Rejected { code } => {
                return Err(AdmissionRejectReason::SteamDenied { code });
            }
            VerdictState::Approved => {}
        }
        match entry.content {
            VerdictState::Pending => return Err(AdmissionRejectReason::ContentVerdictMissing),
            VerdictState::Rejected { code } => {
                return Err(AdmissionRejectReason::ContentDenied { code });
            }
            VerdictState::Approved => {}
        }
        entry.admitted = true;
        Ok(entry.request)
    }

    /// Revoke the pending request and any granted verdicts/authority immediately.
    /// Does not mark the provider stream closed.
    pub fn cancel_request(&mut self, session: SessionId) -> bool {
        let Some(entry) = self
            .active
            .iter_mut()
            .find(|entry| entry.request.session == session)
        else {
            return false;
        };
        if entry.cancelled {
            return false;
        }
        entry.cancelled = true;
        entry.admitted = false;
        entry.steam = VerdictState::Pending;
        entry.content = VerdictState::Pending;
        true
    }

    /// Revoke any active request for `session` and retire it from the active table.
    /// If the provider stream has not been proven closed, retains an unclosed-stream
    /// block for `expected_steam_id` so replacement verifications cannot alias it.
    pub fn retire_session(&mut self, session: SessionId) -> bool {
        let Some(index) = self
            .active
            .iter()
            .position(|entry| entry.request.session == session)
        else {
            return false;
        };
        let entry = self.active.swap_remove(index);
        if !entry.provider_stream_closed {
            debug_assert!(self.unclosed_streams.len() < self.unclosed_capacity);
            self.unclosed_streams.push(UnclosedStream {
                steam_id: entry.request.expected_steam_id,
                request_id: entry.request.request_id,
                session: entry.request.session,
                local_key: entry.request.local_key,
            });
        }
        true
    }

    /// Confirm that the provider result stream for `(steam_id, request_id)` is closed.
    pub fn mark_provider_stream_closed(
        &mut self,
        steam_id: u64,
        request_id: PendingRequestId,
    ) -> bool {
        if let Some(entry) = self.active.iter_mut().find(|entry| {
            entry.request.expected_steam_id == steam_id
                && entry.request.request_id == request_id
                && !entry.provider_stream_closed
        }) {
            entry.provider_stream_closed = true;
            return true;
        }
        if let Some(index) = self
            .unclosed_streams
            .iter()
            .position(|stream| stream.steam_id == steam_id && stream.request_id == request_id)
        {
            self.unclosed_streams.swap_remove(index);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionRegistry;
    use std::net::{Ipv4Addr, SocketAddr};

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }

    #[test]
    fn steam_and_content_verdicts_both_required_for_exact_active_request() {
        let mut reg = SessionRegistry::new(2).unwrap();
        let s1 = reg.admit(peer(1), ()).unwrap();
        let mut gate = AdmissionGate::new(2, 8);
        let req = gate.open_request(s1, 7, 76561198000000001).unwrap();

        assert_eq!(
            gate.try_admit(s1, 7),
            Err(AdmissionRejectReason::SteamVerdictMissing)
        );
        assert_eq!(
            gate.apply_content_verdict(ContentVerdictEvent {
                session: s1,
                local_key: 7,
                expected_steam_id: 76561198000000001,
                request_id: req.request_id,
                verdict: ContentVerdict::Approved,
            }),
            Ok(AdmissionProgress::AwaitingSteam)
        );
        assert_eq!(
            gate.try_admit(s1, 7),
            Err(AdmissionRejectReason::SteamVerdictMissing)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 76561198000000001,
                verdict: SteamVerdict::Approved,
            }),
            Ok(AdmissionProgress::ReadyForAdmission(req))
        );
        assert_eq!(gate.try_admit(s1, 7), Ok(req));
        assert!(gate.is_admitted(s1));
        assert_eq!(
            gate.try_admit(s1, 7),
            Err(AdmissionRejectReason::AlreadyAdmitted)
        );
    }

    #[test]
    fn correlated_ticket_revocation_is_terminal_before_and_after_admission() {
        for admitted in [false, true] {
            let mut reg = SessionRegistry::new(1).unwrap();
            let session = reg.admit(peer(1), ()).unwrap();
            let mut gate = AdmissionGate::new(1, 1);
            let req = gate.open_request(session, 7, 42).unwrap();
            let event = |verdict| SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 42,
                verdict,
            };
            gate.apply_steam_verdict(event(SteamVerdict::Approved))
                .unwrap();
            if admitted {
                gate.apply_content_verdict(ContentVerdictEvent {
                    session,
                    local_key: 7,
                    expected_steam_id: 42,
                    request_id: req.request_id,
                    verdict: ContentVerdict::Approved,
                })
                .unwrap();
                gate.try_admit(session, 7).unwrap();
            }
            let revoke = event(SteamVerdict::Rejected { code: 6 });
            assert!(
                gate.apply_steam_verdict(SteamVerdictEvent {
                    reported_steam_id: 99,
                    ..revoke
                })
                .is_err()
            );
            assert_eq!(gate.is_admitted(session), admitted);
            assert_eq!(
                gate.apply_steam_verdict(revoke),
                Ok(AdmissionProgress::Denied)
            );
            assert!(!gate.is_admitted(session));
            assert!(
                gate.apply_steam_verdict(event(SteamVerdict::Approved))
                    .is_err()
            );
            assert_eq!(
                gate.try_admit(session, 7),
                Err(AdmissionRejectReason::SteamDenied { code: 6 })
            );
        }
    }

    #[test]
    fn rejects_steam_id_only_mismatches_duplicates_and_post_cancel() {
        let mut reg = SessionRegistry::new(2).unwrap();
        let s1 = reg.admit(peer(1), ()).unwrap();
        let s2 = reg.admit(peer(2), ()).unwrap();
        let mut gate = AdmissionGate::new(2, 8);
        let req = gate.open_request(s1, 10, 42).unwrap();

        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::SteamIdOnly { steam_id: 42 },
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::SteamIdOnlyUnattributed)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(PendingAuthRequest {
                    session: s2,
                    ..req
                }),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::UnknownOrStaleSession)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(PendingAuthRequest {
                    local_key: 11,
                    ..req
                }),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::LocalKeyMismatch)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 99,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::SteamIdMismatch)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(PendingAuthRequest {
                    request_id: PendingRequestId(NonZeroU64::new(req.request_id.get() + 1).unwrap()),
                    ..req
                }),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::RequestIdMismatch)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Ok(AdmissionProgress::AwaitingContent)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::DuplicateSteamVerdict)
        );
        assert_eq!(
            gate.apply_content_verdict(ContentVerdictEvent {
                session: s1,
                local_key: 10,
                expected_steam_id: 42,
                request_id: req.request_id,
                verdict: ContentVerdict::Rejected { code: 5 },
            }),
            Ok(AdmissionProgress::Denied)
        );
        assert_eq!(
            gate.apply_content_verdict(ContentVerdictEvent {
                session: s1,
                local_key: 10,
                expected_steam_id: 42,
                request_id: req.request_id,
                verdict: ContentVerdict::Approved,
            }),
            Err(AdmissionRejectReason::DuplicateContentVerdict)
        );
        assert_eq!(
            gate.try_admit(s1, 10),
            Err(AdmissionRejectReason::ContentDenied { code: 5 })
        );

        assert!(gate.cancel_request(s1));
        assert!(!gate.cancel_request(s1));
        assert_eq!(
            gate.try_admit(s1, 10),
            Err(AdmissionRejectReason::RequestCancelled)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(req),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::RequestCancelled)
        );
    }

    #[test]
    fn blocks_replacement_for_steam_id_until_prior_stream_is_proven_closed() {
        let mut reg = SessionRegistry::new(1).unwrap();
        let old_session = reg.admit(peer(1), ()).unwrap();
        let mut gate = AdmissionGate::new(1, 8);
        let old_req = gate.open_request(old_session, 7, 42).unwrap();

        assert!(gate.retire_session(old_session));
        assert_eq!(reg.remove(old_session), Some(()));
        let new_session = reg.admit(peer(1), ()).unwrap();
        assert_ne!(old_session, new_session);

        assert_eq!(
            gate.open_request(new_session, 7, 42),
            Err(AdmissionOpenError::PriorProviderStreamUnclosed)
        );
        // Different SteamID is unaffected.
        let other_req = gate.open_request(new_session, 7, 99).unwrap();
        assert!(gate.mark_provider_stream_closed(99, other_req.request_id));
        assert!(gate.retire_session(new_session));
        assert_eq!(reg.remove(new_session), Some(()));
        let third_session = reg.admit(peer(1), ()).unwrap();

        // Wrong request_id or SteamID cannot close SteamID 42's stream.
        assert!(!gate.mark_provider_stream_closed(42, other_req.request_id));
        assert!(!gate.mark_provider_stream_closed(99, old_req.request_id));
        assert_eq!(
            gate.open_request(third_session, 7, 42),
            Err(AdmissionOpenError::PriorProviderStreamUnclosed)
        );

        // Proving the exact prior stream closed unblocks SteamID 42 with a fresh request_id.
        assert!(gate.mark_provider_stream_closed(42, old_req.request_id));
        let replacement = gate.open_request(third_session, 7, 42).unwrap();
        assert_ne!(replacement.request_id, old_req.request_id);
        assert_eq!(replacement.session, third_session);

        // Old verdict cannot be applied to the replacement session.
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::Correlated(old_req),
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::UnknownOrStaleSession)
        );
        assert_eq!(
            gate.apply_steam_verdict(SteamVerdictEvent {
                correlation: SteamResultCorrelation::SteamIdOnly { steam_id: 42 },
                reported_steam_id: 42,
                verdict: SteamVerdict::Approved,
            }),
            Err(AdmissionRejectReason::SteamIdOnlyUnattributed)
        );
    }
}
