//! Persistent caller-configured input loop. This does not establish client readiness.
use super::{
    WindowsHandshakeCrypto,
    admission_gate::{
        AdmissionProgress, AdmissionRejectReason, ContentVerdictEvent, PendingAuthRequest,
        PendingRequestId,
    },
    input_driver_windows::{
        DatagramIo, DatagramPoll, DriverPoll, DriverReceiveError, DriverResult, DriverResultRef,
        InputBuffers, WindowsInputDriver,
    },
    manager_windows::{
        ClientStateError, ControlNotifier, DisconnectCompletionOutcome, JoinChallengeOutputError,
        PlayerLoginServerMeta, ProcessedServices, ReplySink, TransportTelemetrySnapshot,
        WindowsInputManager,
    },
    miss_admission::{MissAdmissionPolicy, RetireCommittedAdmission},
    post_ccca_wire::{
        CreateIdentityMessage, LoginPreloadMessage, LoginStatusMessage, LoginTimeMessage,
        MissionHeaderMessage, MissionParamsMessage, ServerTimeMessage,
    },
};
use crate::{
    SessionId,
    rate_limiter::{RateLimitDecision, RateLimitPolicy, RateLimitStats},
};
use dayz_transport::RawSendOutcome;

/// External evidence still required before claiming a matching client can connect.
pub const CLIENT_READINESS_PREREQUISITES: &[&str] = &[
    "native source-eight provenance and callback selection",
    "admission and authentication behavior",
    "downstream service, transport and client compatibility",
];

/// Owns the components across polls; the caller supplies all policy and service choices.
/// Crypto is borrowed per poll to avoid self-referential provider ownership.
pub struct ServerInputRuntime<I, N, A, C> {
    driver: WindowsInputDriver<I>,
    manager: WindowsInputManager<N>,
    admission: A,
    services: C,
    buffers: InputBuffers,
    stopped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stopped;

/// Summary of one bounded non-blocking burst receive cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BurstPollStats {
    pub received: usize,
    pub zero_length: usize,
    pub reached_would_block: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum QueueProcessError<E> {
    Stopped,
    AdmissionPoisoned,
    Output(JoinChallengeOutputError<E>),
}

impl<I, N, A, C> ServerInputRuntime<I, N, A, C> {
    pub fn new(io: I, manager: WindowsInputManager<N>, admission: A, services: C) -> Self {
        Self {
            driver: WindowsInputDriver::new(io),
            manager,
            admission,
            services,
            buffers: InputBuffers::new(),
            stopped: false,
        }
    }
    /// Stop receiving; this does not reconcile sessions or policy-owned reservations.
    pub fn stop(&mut self) {
        self.stopped = true;
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }
    pub fn manager(&self) -> &WindowsInputManager<N> {
        &self.manager
    }
    pub fn admission_policy(&self) -> &A {
        &self.admission
    }
    pub fn admission_policy_mut(&mut self) -> &mut A {
        &mut self.admission
    }
    pub fn apply_steam_validation(
        &mut self,
        steam_id: u64,
        response_code: i32,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        self.manager.apply_steam_validation(steam_id, response_code)
    }
    pub fn drain_pending_steam_closures(&mut self) -> Vec<(u64, PendingRequestId)> {
        self.manager.drain_pending_steam_closures()
    }
    pub fn mark_provider_stream_closed(
        &mut self,
        steam_id: u64,
        request_id: PendingRequestId,
    ) -> bool {
        self.manager
            .mark_provider_stream_closed(steam_id, request_id)
    }
    pub fn active_auth_session(&self) -> Option<SessionId> {
        self.manager.active_auth_session()
    }
    pub fn active_auth_sessions(&self) -> Vec<SessionId> {
        self.manager.active_auth_sessions()
    }
    pub fn active_auth_sessions_into(&self, out: &mut Vec<SessionId>) {
        self.manager.active_auth_sessions_into(out);
    }
    pub fn inactive_pending_sessions_into(&self, now_us: u64, out: &mut Vec<SessionId>) {
        self.manager.inactive_pending_sessions_into(now_us, out);
    }
    pub fn session_for_steam_id(&self, steam_id: u64) -> Option<SessionId> {
        self.manager.session_for_steam_id(steam_id)
    }
    pub fn active_auth_request_details(&self, session: SessionId) -> Option<PendingAuthRequest> {
        self.manager.active_auth_request_details(session)
    }
    pub fn session_peer(&self, session: SessionId) -> Option<std::net::SocketAddr> {
        self.manager.session_peer(session)
    }
    pub fn is_session_admitted(&self, session: SessionId) -> bool {
        self.manager.is_session_admitted(session)
    }
    pub fn pending_stage4_identity_summary(
        &self,
        session: SessionId,
    ) -> Option<(i32, u64, String, String)> {
        self.manager.pending_stage4_identity_summary(session)
    }
    pub fn record_create_identity(
        &mut self,
        session: SessionId,
        msg: CreateIdentityMessage,
    ) -> Result<u64, AdmissionRejectReason> {
        self.manager.record_create_identity(session, msg)
    }
    pub fn apply_content_verdict(
        &mut self,
        event: ContentVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        self.manager.apply_content_verdict(event)
    }
    pub fn try_complete_admission(
        &mut self,
        session: SessionId,
    ) -> Result<PendingAuthRequest, AdmissionRejectReason> {
        self.manager.try_complete_admission(session)
    }
    pub fn record_client_state_transition(
        &mut self,
        session: SessionId,
        new_state: u32,
    ) -> Result<(u32, u32), ClientStateError> {
        self.manager
            .record_client_state_transition(session, new_state)
    }
    pub fn mark_stage4_world_entered(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<bool, ClientStateError> {
        self.manager
            .mark_stage4_world_entered(session, server_state)
    }
    pub fn stage4_client_state(&self, session: SessionId) -> Option<u32> {
        self.manager.stage4_client_state(session)
    }
    pub fn is_stage4_world_entered(&self, session: SessionId) -> bool {
        self.manager.is_stage4_world_entered(session)
    }
    pub fn rate_limit_policy(&self) -> RateLimitPolicy {
        self.manager.rate_limit_policy()
    }
    pub fn set_rate_limit_policy(&mut self, policy: RateLimitPolicy) {
        self.manager.set_rate_limit_policy(policy);
    }
    pub fn check_session_rpc_rate(
        &mut self,
        session: SessionId,
        eid: u32,
    ) -> Option<RateLimitDecision> {
        self.manager.check_session_rpc_rate(session, eid)
    }
    pub fn check_session_rpc_rate_at(
        &mut self,
        session: SessionId,
        eid: u32,
        now_us: u64,
    ) -> Option<RateLimitDecision> {
        self.manager.check_session_rpc_rate_at(session, eid, now_us)
    }
    pub fn check_session_stage5_payload_at(
        &mut self,
        session: SessionId,
        payload: &[u8],
        now_us: u64,
    ) -> Option<RateLimitDecision> {
        self.manager
            .check_session_stage5_payload_at(session, payload, now_us)
    }
    pub fn session_rate_limit_stats(&self, session: SessionId) -> Option<RateLimitStats> {
        self.manager.session_rate_limit_stats(session)
    }
    pub fn set_transport_timing_enabled(&mut self, enabled: bool) {
        self.manager.set_transport_timing_enabled(enabled);
    }
    pub fn transport_timing_enabled(&self) -> bool {
        self.manager.transport_timing_enabled()
    }
    pub fn transport_telemetry(&self) -> TransportTelemetrySnapshot {
        self.manager.transport_telemetry()
    }
    pub fn reset_transport_telemetry(&mut self) {
        self.manager.reset_transport_telemetry();
    }
    pub fn reliable_unacked_inflight(&self) -> u64 {
        self.manager.reliable_unacked_inflight()
    }
    pub fn reliable_packets_acked(&self) -> u64 {
        self.manager.reliable_packets_acked()
    }
    pub fn buffers(&self) -> &InputBuffers {
        &self.buffers
    }
    /// Returns the original owners, including any poisoned manager and policy custody.
    pub fn into_parts(self) -> (I, WindowsInputManager<N>, A, C, InputBuffers) {
        (
            self.driver.into_io(),
            self.manager,
            self.admission,
            self.services,
            self.buffers,
        )
    }
}

impl<I, N, A: RetireCommittedAdmission, C> ServerInputRuntime<I, N, A, C> {
    /// Retire the generation captured by the connection owner. An address or
    /// a numeric player key alone cannot identify the disconnect. Cleanup is
    /// also available after stopping input.
    pub fn disconnect(&mut self, session: SessionId) -> bool {
        let record = self.manager.remove(session);
        let removed = record.is_some();
        drop(record);
        let retired = self.admission.retire_committed(session);
        removed || retired
    }
}

impl<I: ReplySink, N, A: RetireCommittedAdmission, C> ServerInputRuntime<I, N, A, C> {
    /// Server-initiated disconnect (`0x777814a1`, `0x4001`): enqueue, attempt
    /// outbound `sendto`, verify `(local_key, session_id)` generation match on
    /// completion, and reconcile the transport reservation only on retirement.
    pub fn disconnect_after_output(
        &mut self,
        session: SessionId,
        reason: u32,
    ) -> Result<DisconnectCompletionOutcome, JoinChallengeOutputError<()>> {
        let outcome =
            self.manager
                .dispatch_server_disconnect(session, reason, self.driver.io_mut())?;
        if matches!(outcome, DisconnectCompletionOutcome::Retired { .. }) {
            let _ = self.admission.retire_committed(session);
        }
        Ok(outcome)
    }

    /// Retire pending sessions whose verified receive-activity timer has
    /// reached the 10-second (`INACTIVITY_TIMEOUT_US`) threshold.
    pub fn retire_inactive_sessions(
        &mut self,
        now_us: u64,
        reason: u32,
    ) -> Vec<DisconnectCompletionOutcome> {
        if !self.manager.has_inactive_pending_sessions(now_us) {
            return Vec::new();
        }
        let mut outcomes = Vec::new();
        self.retire_inactive_sessions_into(now_us, reason, &mut outcomes);
        outcomes
    }

    /// Zero-allocation variant of `retire_inactive_sessions` when `out` is reused.
    pub fn retire_inactive_sessions_into(
        &mut self,
        now_us: u64,
        reason: u32,
        out: &mut Vec<DisconnectCompletionOutcome>,
    ) {
        out.clear();
        if !self.manager.has_inactive_pending_sessions(now_us) {
            return;
        }
        let due = self.manager.inactive_pending_sessions(now_us);
        for session in due {
            if let Ok(outcome) = self.disconnect_after_output(session, reason) {
                out.push(outcome);
            }
        }
    }
}

impl<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>
    ServerInputRuntime<I, N, A, C>
{
    /// Send at most one changed login queue position before the next receive.
    pub fn process_auth_queue(
        &mut self,
    ) -> Result<Option<RawSendOutcome>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        self.manager
            .process_auth_queue(self.driver.io_mut())
            .map_err(QueueProcessError::Output)
    }

    /// Configure `PlayerLogin(2)` and `ServerHostname(0x59)` metadata for pending logins.
    pub fn set_player_login_meta(&mut self, meta: PlayerLoginServerMeta) {
        self.manager.set_player_login_meta(meta);
    }
    pub fn set_server_password(&mut self, password: impl Into<String>) {
        self.manager.set_server_password(password);
    }
    pub fn session_rtt_ms(&self, session: SessionId) -> Option<u32> {
        self.manager.session_rtt_ms(session)
    }

    /// Send `PlayerLogin` (`enum = 2`) and `ServerHostname` (`enum = 0x59`) once
    /// for the active `UpdateSent` session.
    pub fn send_pending_player_login(
        &mut self,
        steam_server_id: u64,
        steam_secure: bool,
    ) -> Result<Option<(SessionId, usize)>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_pending_player_login(self.driver.io_mut(), steam_server_id, steam_secure, now_us)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_pending_player_login_for_session(
        &mut self,
        session: SessionId,
        steam_server_id: u64,
        steam_secure: bool,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_pending_player_login_for_session(
                self.driver.io_mut(),
                session,
                steam_server_id,
                steam_secure,
                now_us,
            )
            .map_err(QueueProcessError::Output)
    }

    pub fn send_reliable_game_message(
        &mut self,
        session: SessionId,
        payload: &[u8],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_reliable_game_message(self.driver.io_mut(), session, payload, now_us)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_unreliable_game_message(
        &mut self,
        session: SessionId,
        payload: &[u8],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        self.manager
            .send_unreliable_game_message(self.driver.io_mut(), session, payload)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_reliable_game_messages_batch<P: AsRef<[u8]>>(
        &mut self,
        session: SessionId,
        payloads: &[P],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_reliable_game_messages_batch(self.driver.io_mut(), session, payloads, now_us)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_unreliable_game_messages_batch<P: AsRef<[u8]>>(
        &mut self,
        session: SessionId,
        payloads: &[P],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        self.manager
            .send_unreliable_game_messages_batch(self.driver.io_mut(), session, payloads)
            .map_err(QueueProcessError::Output)
    }

    pub fn try_send_stage4_identity_and_server_state(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<Option<(usize, u32)>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .try_send_stage4_identity_and_server_state(
                self.driver.io_mut(),
                session,
                server_state,
                now_us,
            )
            .map_err(QueueProcessError::Output)
    }

    pub fn send_stage4_server_state(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<usize, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_stage4_server_state(self.driver.io_mut(), session, server_state, now_us)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_stage4_mission_header_and_params(
        &mut self,
        session: SessionId,
        header: &MissionHeaderMessage,
        params: &MissionParamsMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_stage4_mission_header_and_params(
                self.driver.io_mut(),
                session,
                header,
                params,
                now_us,
            )
            .map_err(QueueProcessError::Output)
    }

    pub fn send_stage4_server_time(
        &mut self,
        session: SessionId,
        server_time: &ServerTimeMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_stage4_server_time(self.driver.io_mut(), session, server_time, now_us)
            .map_err(QueueProcessError::Output)
    }

    pub fn send_stage4_login_sequence(
        &mut self,
        session: SessionId,
        status: &LoginStatusMessage,
        login_time: &LoginTimeMessage,
        preload: &LoginPreloadMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        let now_us = self.manager.elapsed_us();
        self.manager
            .send_stage4_login_sequence(
                self.driver.io_mut(),
                session,
                status,
                login_time,
                preload,
                now_us,
            )
            .map_err(QueueProcessError::Output)
    }

    pub fn drain_raw_segmented_frames(&mut self, session: SessionId) -> Vec<Vec<u8>> {
        self.manager.drain_raw_segmented_frames(session)
    }

    pub fn reliable_drop_counters(&self, session: SessionId) -> Option<(u64, u64)> {
        self.manager.reliable_drop_counters(session)
    }

    /// Retransmit due unacknowledged reliable frames or emit a `0x0040` ACK
    /// for pending inbound reliable packets.
    pub fn process_channel_timers(
        &mut self,
    ) -> Result<Option<RawSendOutcome>, QueueProcessError<I::Error>> {
        if self.stopped {
            return Err(QueueProcessError::Stopped);
        }
        if self.manager.owner().miss_poison().is_some() {
            return Err(QueueProcessError::AdmissionPoisoned);
        }
        self.manager
            .process_channel_timers(self.driver.io_mut())
            .map_err(QueueProcessError::Output)
    }

    /// `Ok` retains the driver's receive and manager outcomes without interpreting them.
    pub fn poll(
        &mut self,
        crypto: &mut WindowsHandshakeCrypto<'_>,
    ) -> Result<DriverResult<N, I, C>, Stopped> {
        if self.stopped {
            return Err(Stopped);
        }
        Ok(self.driver.poll_once(
            &mut self.manager,
            crypto,
            &mut self.admission,
            &mut self.services,
            &mut self.buffers,
        ))
    }

    /// Zero-copy single-datagram poll: `GameMessage` payload borrows directly from `InputBuffers`.
    pub fn poll_borrowed(
        &mut self,
        crypto: &mut WindowsHandshakeCrypto<'_>,
    ) -> Result<DriverResultRef<'_, N, I, C>, Stopped> {
        if self.stopped {
            return Err(Stopped);
        }
        Ok(self.driver.poll_once_borrowed(
            &mut self.manager,
            crypto,
            &mut self.admission,
            &mut self.services,
            &mut self.buffers,
        ))
    }

    /// Drains up to `max_datagrams` ready UDP packets in one non-blocking burst,
    /// stopping early on `WouldBlock`. Received outcomes are appended into `out`
    /// after clearing it so callers can reuse `out` across ticks with zero heap allocations.
    pub fn poll_burst(
        &mut self,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        max_datagrams: usize,
        out: &mut Vec<DriverPoll<N, I, C>>,
    ) -> Result<Result<BurstPollStats, DriverReceiveError<I::ReceiveError>>, Stopped> {
        if self.stopped {
            return Err(Stopped);
        }
        out.clear();
        let mut stats = BurstPollStats::default();
        for _ in 0..max_datagrams {
            match self.driver.poll_once(
                &mut self.manager,
                crypto,
                &mut self.admission,
                &mut self.services,
                &mut self.buffers,
            ) {
                Ok(poll) => match poll.receipt() {
                    DatagramPoll::WouldBlock => {
                        stats.reached_would_block = true;
                        break;
                    }
                    DatagramPoll::ZeroLengthDatagram => {
                        stats.zero_length += 1;
                    }
                    DatagramPoll::Received { .. } => {
                        stats.received += 1;
                        out.push(poll);
                    }
                },
                Err(err) => return Ok(Err(err)),
            }
        }
        Ok(Ok(stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        handshake::{
            HandshakeOwner,
            dispatch_windows::tests::{rsa, source},
            manager_windows::{
                ControlValues, ManagerControl, ReplySink, UnavailableProcessedServices,
            },
            miss_admission::{MissDecision, MissPolicyError, MissReservation, RetainedAdmission},
        },
        outer_association::OuterAssociations,
    };
    use dayz_transport::{
        RawSendOutcome, control_event_windows::OwnedControlEvent,
        peer_keys_windows::PeerKeyProvider, receive_crypto_windows::HashMode,
        rsa_public_windows::RsaBindingProvider,
    };
    use std::net::SocketAddr;
    struct Io {
        reads: usize,
    }
    impl ReplySink for Io {
        type Error = ();
        fn submit(&mut self, _: SocketAddr, _: &[u8]) -> Result<RawSendOutcome, ()> {
            Ok(RawSendOutcome::WouldBlock)
        }
    }
    impl DatagramIo for Io {
        type ReceiveError = ();
        fn receive(
            &mut self,
            bytes: &mut [u8; 2047],
        ) -> Result<super::super::input_driver_windows::DatagramPoll, ()> {
            self.reads += 1;
            if self.reads == 1 {
                bytes[..2].copy_from_slice(&[0, 0]);
                Ok(super::super::input_driver_windows::DatagramPoll::Received {
                    source: source(1),
                    length: 2,
                })
            } else {
                Ok(super::super::input_driver_windows::DatagramPoll::WouldBlock)
            }
        }
    }
    struct Disabled {
        calls: usize,
    }
    impl MissAdmissionPolicy for Disabled {
        fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            self.calls += 1;
            Ok(MissDecision::Disabled)
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            panic!("disabled")
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            panic!("disabled")
        }
    }
    #[test]
    fn persistent_poll_and_stop_preserve_owners() {
        let manager = WindowsInputManager::new(
            HandshakeOwner::new(1, 1).unwrap(),
            OuterAssociations::new(256, 1).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(true, false).unwrap(),
        );
        let mut runtime = ServerInputRuntime::new(
            Io { reads: 0 },
            manager,
            Disabled { calls: 0 },
            UnavailableProcessedServices,
        );
        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
        let first = runtime.poll(&mut crypto).unwrap().unwrap();
        assert!(matches!(
            first.receipt(),
            super::super::input_driver_windows::DatagramPoll::Received { length: 2, .. }
        ));
        assert!(first.into_parts().1.is_some());
        assert!(matches!(
            runtime.poll(&mut crypto).unwrap().unwrap().receipt(),
            super::super::input_driver_windows::DatagramPoll::WouldBlock
        ));
        runtime.stop();
        assert!(runtime.poll(&mut crypto).is_err());
        assert_eq!(runtime.process_auth_queue(), Err(QueueProcessError::Stopped));
        let (io, manager, policy, _, _) = runtime.into_parts();
        assert_eq!(io.reads, 2);
        assert_eq!(policy.calls, 1);
        assert!(manager.owner().miss_poison().is_none());
    }
    struct PanicAdmission;
    impl MissAdmissionPolicy for PanicAdmission {
        fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            panic!("fixture")
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            unreachable!()
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            unreachable!()
        }
    }
    #[test]
    fn poison_prevents_another_receive_and_survives_shutdown() {
        let manager = WindowsInputManager::new(
            HandshakeOwner::new(1, 1).unwrap(),
            OuterAssociations::new(256, 1).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            OwnedControlEvent::new(true, false).unwrap(),
        );
        let mut runtime = ServerInputRuntime::new(
            Io { reads: 0 },
            manager,
            PanicAdmission,
            UnavailableProcessedServices,
        );
        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
        let result = runtime
            .poll(&mut crypto)
            .unwrap()
            .unwrap()
            .into_parts()
            .1
            .unwrap();
        assert!(result.is_err());
        assert!(matches!(
            runtime.poll(&mut crypto).unwrap(),
            Err(super::super::input_driver_windows::DriverReceiveError::AdmissionPoisoned(_))
        ));
        assert_eq!(
            runtime.process_auth_queue(),
            Err(QueueProcessError::AdmissionPoisoned)
        );
        runtime.stop();
        let (io, manager, _, _, _) = runtime.into_parts();
        assert_eq!(io.reads, 1);
        assert!(manager.owner().miss_poison().is_some());
    }

    struct BurstIo {
        queued: usize,
        reads: usize,
    }
    impl ReplySink for BurstIo {
        type Error = ();
        fn submit(&mut self, _: SocketAddr, _: &[u8]) -> Result<RawSendOutcome, ()> {
            Ok(RawSendOutcome::WouldBlock)
        }
    }
    impl DatagramIo for BurstIo {
        type ReceiveError = ();
        fn receive(
            &mut self,
            bytes: &mut [u8; 2047],
        ) -> Result<super::super::input_driver_windows::DatagramPoll, ()> {
            self.reads += 1;
            if self.reads <= self.queued {
                bytes[..2].copy_from_slice(&[0, 0]);
                Ok(DatagramPoll::Received {
                    source: source(self.reads as u16),
                    length: 2,
                })
            } else {
                Ok(DatagramPoll::WouldBlock)
            }
        }
    }

    #[test]
    fn poll_burst_drains_up_to_budget_and_until_would_block() {
        let make_runtime = |queued: usize| {
            let manager = WindowsInputManager::new(
                HandshakeOwner::new(8, 8).unwrap(),
                OuterAssociations::new(256, 1).unwrap(),
                ManagerControl {
                    state: 0,
                    flag: false,
                    timer_bits: 0,
                },
                ControlValues {
                    client: 0,
                    server: 0,
                },
                OwnedControlEvent::new(true, false).unwrap(),
            );
            ServerInputRuntime::new(
                BurstIo { queued, reads: 0 },
                manager,
                Disabled { calls: 0 },
                UnavailableProcessedServices,
            )
        };

        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);

        // 1. Drain 5 queued datagrams with budget 16 -> stops at WouldBlock.
        let mut rt = make_runtime(5);
        let mut out = Vec::with_capacity(16);
        let stats = rt.poll_burst(&mut crypto, 16, &mut out).unwrap().unwrap();
        assert_eq!(
            stats,
            BurstPollStats {
                received: 5,
                zero_length: 0,
                reached_would_block: true,
            }
        );
        assert_eq!(out.len(), 5);
        let mut auth_buf = Vec::new();
        rt.active_auth_sessions_into(&mut auth_buf);
        assert!(auth_buf.is_empty());

        // 2. Drain capped at budget 4 out of 10 queued datagrams -> drains 4 then remaining 6.
        let mut rt2 = make_runtime(10);
        let stats1 = rt2.poll_burst(&mut crypto, 4, &mut out).unwrap().unwrap();
        assert_eq!(
            stats1,
            BurstPollStats {
                received: 4,
                zero_length: 0,
                reached_would_block: false,
            }
        );
        assert_eq!(out.len(), 4);
        let stats2 = rt2.poll_burst(&mut crypto, 16, &mut out).unwrap().unwrap();
        assert_eq!(
            stats2,
            BurstPollStats {
                received: 6,
                zero_length: 0,
                reached_would_block: true,
            }
        );
        assert_eq!(out.len(), 6);
    }
}
