//! One simulation owner with bounded input work. Ordering here is Rust policy,
//! not a recovered native scheduler or a declaration of client readiness.
use crate::{
    alpha_mission::MissionSnapshot,
    owned_lifecycle::{OwnedMissionLifecycle, ServicePhase, ServiceTickError, StoppedReceipt},
};
use dayz_session::{
    SessionId,
    handshake::{
        WindowsHandshakeCrypto,
        admission_gate::{
            AdmissionProgress, AdmissionRejectReason, ContentVerdictEvent, PendingAuthRequest,
            PendingRequestId,
        },
        input_driver_windows::{DatagramIo, DriverResult},
        manager_windows::{
            ClientStateError, ControlNotifier, DisconnectCompletionOutcome,
            JoinChallengeOutputError, ProcessedServices, ReplySink, TransportTelemetrySnapshot,
        },
        miss_admission::{MissAdmissionPolicy, RetireCommittedAdmission},
        post_ccca_wire::{
            ClientStateMessage, CreateIdentityMessage, LoginPreloadMessage, LoginStatusMessage,
            LoginTimeMessage, MissionHeaderMessage, MissionParamsMessage, PlayerClientStateMessage,
            ServerTimeMessage,
        },
        server_input_windows::{QueueProcessError, ServerInputRuntime, Stopped},
    },
};
use dayz_transport::RawSendOutcome;

/// Does not choose an admission policy, a source identity or any wire values.
pub struct ServerRuntime<I, N, A, C> {
    mission: OwnedMissionLifecycle,
    input: ServerInputRuntime<I, N, A, C>,
}

/// A failed attachment returns both original owners without receiving a packet.
pub struct AttachFailure<I, N, A, C> {
    pub actual: ServicePhase,
    pub mission: OwnedMissionLifecycle,
    pub input: ServerInputRuntime<I, N, A, C>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepError {
    InputStopped,
    Mission(ServiceTickError),
}

/// Inspect every nested result. A successful tick is preserved even when input
/// fails, and a successful receive is not a successful manager/service result.
#[must_use = "Inspect input, driver and manager outcomes; a tick is not client admission"]
pub struct StepOutcome<N: ControlNotifier, I: DatagramIo, C: ProcessedServices> {
    pub mission: MissionSnapshot,
    pub auth_queue: Result<Option<RawSendOutcome>, QueueProcessError<I::Error>>,
    pub channel_timers: Result<Option<RawSendOutcome>, QueueProcessError<I::Error>>,
    pub input: Result<DriverResult<N, I, C>, Stopped>,
}

/// Input remains owned and stopped, including poisoned managers and outstanding
/// policy reservations. The caller must reconcile custody before discarding it.
#[must_use = "Retain stopped input custody; shutdown does not reconcile reservations"]
pub struct StoppedServer<I, N, A, C> {
    pub mission: StoppedReceipt,
    pub input: ServerInputRuntime<I, N, A, C>,
}

impl<I, N, A, C> ServerRuntime<I, N, A, C> {
    /// `Started` is the controlled Rust mission phase, not native mission-ready.
    /// A stopped input owner is allowed but cannot perform a subsequent step.
    pub fn attach(
        mission: OwnedMissionLifecycle,
        input: ServerInputRuntime<I, N, A, C>,
    ) -> Result<Self, AttachFailure<I, N, A, C>> {
        let actual = mission.snapshot().service_phase;
        if actual != ServicePhase::Started {
            return Err(AttachFailure {
                actual,
                mission,
                input,
            });
        }
        Ok(Self { mission, input })
    }

    pub fn snapshot(&self) -> crate::owned_lifecycle::LifecycleSnapshot {
        self.mission.snapshot()
    }

    /// Revoke further reads before shutting down the mission. No session or
    /// reservation is silently removed, and no socket-close proof is implied.
    pub fn shutdown(mut self) -> StoppedServer<I, N, A, C> {
        self.input.stop();
        StoppedServer {
            mission: self.mission.shutdown(),
            input: self.input,
        }
    }
    #[inline]
    pub fn admission_policy_mut(&mut self) -> &mut A {
        self.input.admission_policy_mut()
    }
    #[inline]
    pub fn input_mut(&mut self) -> &mut ServerInputRuntime<I, N, A, C> {
        &mut self.input
    }
    #[inline]
    pub fn set_transport_timing_enabled(&mut self, enabled: bool) {
        self.input.set_transport_timing_enabled(enabled);
    }
    #[inline]
    pub fn transport_timing_enabled(&self) -> bool {
        self.input.transport_timing_enabled()
    }
    #[inline]
    pub fn transport_telemetry(&self) -> TransportTelemetrySnapshot {
        self.input.transport_telemetry()
    }
    #[inline]
    pub fn reset_transport_telemetry(&mut self) {
        self.input.reset_transport_telemetry();
    }
    #[inline]
    pub fn reliable_unacked_inflight(&self) -> u64 {
        self.input.reliable_unacked_inflight()
    }
    #[inline]
    pub fn reliable_packets_acked(&self) -> u64 {
        self.input.reliable_packets_acked()
    }
    pub fn apply_steam_validation(
        &mut self,
        steam_id: u64,
        response_code: i32,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        self.input.apply_steam_validation(steam_id, response_code)
    }
    pub fn drain_pending_steam_closures(&mut self) -> Vec<(u64, PendingRequestId)> {
        self.input.drain_pending_steam_closures()
    }
    pub fn mark_provider_stream_closed(
        &mut self,
        steam_id: u64,
        request_id: PendingRequestId,
    ) -> bool {
        self.input
            .mark_provider_stream_closed(steam_id, request_id)
    }
    pub fn active_auth_session(&self) -> Option<SessionId> {
        self.input.active_auth_session()
    }
    pub fn active_auth_sessions(&self) -> Vec<SessionId> {
        self.input.active_auth_sessions()
    }
    pub fn session_for_steam_id(&self, steam_id: u64) -> Option<SessionId> {
        self.input.session_for_steam_id(steam_id)
    }
    pub fn active_auth_request_details(&self, session: SessionId) -> Option<PendingAuthRequest> {
        self.input.active_auth_request_details(session)
    }
    pub fn is_session_admitted(&self, session: SessionId) -> bool {
        self.input.is_session_admitted(session)
    }
    pub fn pending_stage4_identity_summary(
        &self,
        session: SessionId,
    ) -> Option<(i32, u64, String, String)> {
        self.input.pending_stage4_identity_summary(session)
    }
    pub fn record_create_identity(
        &mut self,
        session: SessionId,
        msg: CreateIdentityMessage,
    ) -> Result<u64, AdmissionRejectReason> {
        self.input.record_create_identity(session, msg)
    }
    pub fn apply_content_verdict(
        &mut self,
        event: ContentVerdictEvent,
    ) -> Result<AdmissionProgress, AdmissionRejectReason> {
        self.input.apply_content_verdict(event)
    }
    pub fn try_complete_admission(
        &mut self,
        session: SessionId,
    ) -> Result<PendingAuthRequest, AdmissionRejectReason> {
        self.input.try_complete_admission(session)
    }
    pub fn record_client_state_transition(
        &mut self,
        session: SessionId,
        new_state: u32,
    ) -> Result<(u32, u32), ClientStateError> {
        self.input
            .record_client_state_transition(session, new_state)
    }
    pub fn mark_stage4_world_entered(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<bool, ClientStateError> {
        self.input.mark_stage4_world_entered(session, server_state)
    }
}

impl<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>
    ServerRuntime<I, N, A, C>
{
    /// Advance one mission tick, then attempt at most one datagram. Invalid tick
    /// input consumes no datagram. Input failure preserves the completed tick.
    /// No sleep, retry loop, queue growth or automatic success conversion occurs.
    #[inline]
    pub fn step(
        &mut self,
        elapsed_ms: u64,
        crypto: &mut WindowsHandshakeCrypto<'_>,
    ) -> Result<StepOutcome<N, I, C>, StepError> {
        if self.input.is_stopped() {
            return Err(StepError::InputStopped);
        }
        let mission = self.mission.tick(elapsed_ms).map_err(StepError::Mission)?;
        // The queue owner selects its waiting head and reserves its one lane;
        // this is separate from input callbacks and never grants admission.
        let auth_queue = self.input.process_auth_queue();
        let channel_timers = self.input.process_channel_timers();
        let input = self.input.poll(crypto);
        Ok(StepOutcome {
            mission,
            auth_queue,
            channel_timers,
            input,
        })
    }

    /// Poll at most one additional queued datagram without advancing the mission tick.
    #[inline]
    pub fn poll_next_input(
        &mut self,
        crypto: &mut WindowsHandshakeCrypto<'_>,
    ) -> Result<DriverResult<N, I, C>, Stopped> {
        self.input.poll(crypto)
    }

    /// Process one additional waiting auth-queue entry without advancing the mission tick.
    #[inline]
    pub fn process_auth_queue_once(
        &mut self,
    ) -> Result<Option<RawSendOutcome>, QueueProcessError<I::Error>> {
        self.input.process_auth_queue()
    }

    /// Process one additional due channel timer without advancing the mission tick.
    #[inline]
    pub fn process_channel_timers_once(
        &mut self,
    ) -> Result<Option<RawSendOutcome>, QueueProcessError<I::Error>> {
        self.input.process_channel_timers()
    }
}

impl<I, N, A: RetireCommittedAdmission, C> ServerRuntime<I, N, A, C> {
    #[inline]
    pub fn admission_policy(&self) -> &A {
        self.input.admission_policy()
    }

    /// Apply a retirement identified by the local owner of this generation.
    pub fn disconnect(&mut self, session: SessionId) -> bool {
        self.input.disconnect(session)
    }

    #[inline]
    pub fn elapsed_us(&self) -> u64 {
        self.input.manager().elapsed_us()
    }
}

impl<I: ReplySink, N, A: RetireCommittedAdmission, C> ServerRuntime<I, N, A, C> {
    pub fn disconnect_after_output(
        &mut self,
        session: SessionId,
        reason: u32,
    ) -> Result<DisconnectCompletionOutcome, JoinChallengeOutputError<()>> {
        self.input.disconnect_after_output(session, reason)
    }

    pub fn retire_inactive_sessions(
        &mut self,
        now_us: u64,
        reason: u32,
    ) -> Vec<DisconnectCompletionOutcome> {
        self.input.retire_inactive_sessions(now_us, reason)
    }

    #[inline]
    pub fn retire_inactive_sessions_into(
        &mut self,
        now_us: u64,
        reason: u32,
        out: &mut Vec<DisconnectCompletionOutcome>,
    ) {
        self.input.retire_inactive_sessions_into(now_us, reason, out)
    }
}

impl<I: DatagramIo, N: ControlNotifier, A: MissAdmissionPolicy, C: ProcessedServices>
    ServerRuntime<I, N, A, C>
{
    pub fn send_pending_player_login(
        &mut self,
        steam_server_id: u64,
        steam_secure: bool,
    ) -> Result<Option<(SessionId, usize)>, QueueProcessError<I::Error>> {
        self.input
            .send_pending_player_login(steam_server_id, steam_secure)
    }
    pub fn send_pending_player_login_for_session(
        &mut self,
        session: SessionId,
        steam_server_id: u64,
        steam_secure: bool,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        self.input
            .send_pending_player_login_for_session(session, steam_server_id, steam_secure)
    }
    #[inline]
    pub fn send_reliable_game_message(
        &mut self,
        session: SessionId,
        payload: &[u8],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        self.input.send_reliable_game_message(session, payload)
    }
    #[inline]
    pub fn send_unreliable_game_message(
        &mut self,
        session: SessionId,
        payload: &[u8],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        self.input.send_unreliable_game_message(session, payload)
    }
    #[inline]
    pub fn send_reliable_game_messages_batch<P: AsRef<[u8]>>(
        &mut self,
        session: SessionId,
        payloads: &[P],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        self.input
            .send_reliable_game_messages_batch(session, payloads)
    }
    #[inline]
    pub fn send_unreliable_game_messages_batch<P: AsRef<[u8]>>(
        &mut self,
        session: SessionId,
        payloads: &[P],
    ) -> Result<usize, QueueProcessError<I::Error>> {
        self.input
            .send_unreliable_game_messages_batch(session, payloads)
    }
    pub fn send_stage4_client_state(
        &mut self,
        session: SessionId,
        client_state: u32,
    ) -> Result<usize, QueueProcessError<I::Error>> {
        let payload = ClientStateMessage { client_state }.encode();
        self.input.send_reliable_game_message(session, &payload)
    }
    pub fn send_stage4_player_client_state(
        &mut self,
        session: SessionId,
        dpnid: i32,
        client_state: u32,
    ) -> Result<usize, QueueProcessError<I::Error>> {
        let payload = PlayerClientStateMessage {
            dpnid,
            client_state,
        }
        .encode();
        self.input.send_reliable_game_message(session, &payload)
    }
    pub fn try_send_stage4_identity_and_server_state(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<Option<(usize, u32)>, QueueProcessError<I::Error>> {
        self.input
            .try_send_stage4_identity_and_server_state(session, server_state)
    }
    pub fn send_stage4_server_state(
        &mut self,
        session: SessionId,
        server_state: u32,
    ) -> Result<usize, QueueProcessError<I::Error>> {
        self.input.send_stage4_server_state(session, server_state)
    }
    pub fn send_stage4_mission_header_and_params(
        &mut self,
        session: SessionId,
        header: &MissionHeaderMessage,
        params: &MissionParamsMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        self.input
            .send_stage4_mission_header_and_params(session, header, params)
    }
    pub fn send_stage4_server_time(
        &mut self,
        session: SessionId,
        server_time: &ServerTimeMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        self.input.send_stage4_server_time(session, server_time)
    }
    pub fn send_stage4_login_sequence(
        &mut self,
        session: SessionId,
        status: &LoginStatusMessage,
        login_time: &LoginTimeMessage,
        preload: &LoginPreloadMessage,
    ) -> Result<Option<usize>, QueueProcessError<I::Error>> {
        self.input
            .send_stage4_login_sequence(session, status, login_time, preload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{alpha_inputs::AlphaInputs, alpha_mission::AlphaMission};
    use dayz_session::{
        handshake::{
            HandshakeOwner,
            input_driver_windows::{DatagramPoll, DriverReceiveError},
            manager_windows::{
                ControlValues, ManagerControl, ReplySink, UnavailableProcessedServices,
                WindowsInputManager,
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
    use std::{net::SocketAddr, path::Path, sync::atomic::AtomicBool};

    struct Io {
        reads: usize,
    }
    impl ReplySink for Io {
        type Error = ();
        fn submit(&mut self, _: SocketAddr, _: &[u8]) -> Result<RawSendOutcome, ()> {
            panic!("fixture must not send")
        }
    }
    impl DatagramIo for Io {
        type ReceiveError = &'static str;
        fn receive(&mut self, _: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError> {
            self.reads += 1;
            if self.reads == 1 {
                Err("fixture receive failure")
            } else {
                Ok(DatagramPoll::WouldBlock)
            }
        }
    }
    struct Unavailable;
    impl MissAdmissionPolicy for Unavailable {
        fn reserve(&mut self, _: SocketAddr, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            Ok(MissDecision::Unavailable)
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            panic!("unavailable")
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            panic!("unavailable")
        }
    }

    #[test]
    #[ignore = "reads pinned current-cohort assets from DAYZ_ALPHA_SERVER_ROOT; no socket"]
    fn integrated_mission_input_failure_and_shutdown() {
        let path = std::env::var_os("DAYZ_ALPHA_SERVER_ROOT").expect("current cohort root");
        let path = Path::new(&path);
        let inputs = AlphaInputs::load_files(
            &path.join("dta/bin.pbo"),
            &path.join("dta/scripts.pbo"),
            &path.join("mpmissions/dayzOffline.chernarusplus/init.c"),
        )
        .unwrap();
        let mission =
            AlphaMission::start(inputs, &path.join("addons/worlds_chernarusplus.pbo")).unwrap();
        let mission = OwnedMissionLifecycle::new(mission);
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
            OwnedControlEvent::new(false, false).unwrap(),
        );
        let input = ServerInputRuntime::new(
            Io { reads: 0 },
            manager,
            Unavailable,
            UnavailableProcessedServices,
        );
        let mut rejected = match ServerRuntime::attach(mission, input) {
            Err(owners) => owners,
            Ok(_) => panic!("owned mission cannot attach"),
        };
        assert_eq!(rejected.actual, ServicePhase::Owned);
        assert!(
            rejected
                .mission
                .initialize(
                    dayz_world::wrp32::Limits {
                        max_live_bytes: 0,
                        ..Default::default()
                    },
                    &AtomicBool::new(false)
                )
                .is_err()
        );
        assert_eq!(
            rejected.mission.snapshot().service_phase,
            ServicePhase::Owned
        );
        rejected
            .mission
            .initialize(Default::default(), &AtomicBool::new(false))
            .unwrap();
        rejected.mission.start().unwrap();
        let mut server = match ServerRuntime::attach(rejected.mission, rejected.input) {
            Ok(server) => server,
            Err(_) => panic!("started mission must attach"),
        };
        let rsa_provider = RsaBindingProvider::new(1).unwrap();
        let (mut left, mut right) = (None, None);
        assert_eq!(rsa_provider.provision(&mut left, &mut right), 0);
        let rsa = right.unwrap();
        let mut peers = PeerKeyProvider::new(1, HashMode::Ephemeral).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &rsa_provider, &mut peers);
        assert_eq!(
            server.step(60_001, &mut crypto).err(),
            Some(StepError::Mission(ServiceTickError::Tick(
                crate::alpha_mission::TickError::DurationLimit
            )))
        );
        assert_eq!(server.snapshot().mission.tick_count, 0);
        let first = server.step(10, &mut crypto).unwrap();
        assert_eq!(first.mission.tick_count, 1);
        assert!(matches!(
            first.input.unwrap(),
            Err(DriverReceiveError::Receive("fixture receive failure"))
        ));
        let second = server.step(20, &mut crypto).unwrap();
        assert_eq!(second.mission.elapsed_ms, 30);
        assert_eq!(
            second.input.unwrap().ok().unwrap().receipt(),
            DatagramPoll::WouldBlock
        );
        assert!(!server.snapshot().mission.server_ready);
        let mut stopped = server.shutdown();
        assert_eq!(stopped.mission.service_phase, ServicePhase::Stopped);
        assert!(!stopped.mission.mission.mission_lifecycle_running);
        assert!(stopped.input.is_stopped());
        assert!(matches!(stopped.input.poll(&mut crypto), Err(Stopped)));
        let (io, _, _, _, _) = stopped.input.into_parts();
        assert_eq!(io.reads, 2, "invalid tick and stopped input must not read");
    }
}
