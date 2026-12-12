use super::*;
use dayz_session::battleye::Action;

impl Stage4Coordinator {
    pub(super) fn protection_ready(&self, session: SessionId) -> bool {
        self.battleye
            .as_ref()
            .is_none_or(|be| be.verified(session, self.elapsed_ms()))
    }

    pub(crate) fn pump_protection<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        journal: &Journal,
    ) -> std::io::Result<()> {
        let now = self.elapsed_ms();
        let Some(be) = self.battleye.as_mut() else {
            return Ok(());
        };
        for action in be.pump(now, |s| server.is_session_admitted(s))? {
            match action {
                Action::Ready(s) => self.resume_pending_spawn(server, s, journal),
                Action::Send(s, frame) => {
                    if server.is_session_admitted(s)
                        && server.send_reliable_game_message(s, &frame).is_err()
                    {
                        self.reject_protection(server, s, "send_failed", journal);
                    }
                }
                Action::Disconnect(s, why) => self.reject_protection(server, s, why, journal),
            }
        }
        Ok(())
    }

    pub(super) fn reject_protection<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        reason: &'static str,
        journal: &Journal,
    ) {
        record(
            journal,
            Event {
                stage: "battleye_disconnect",
                length: 0,
                source: None,
                sha256: None,
                classification: Some(reason),
                matched_header: None,
            },
        );
        let _ = server.disconnect_after_output(session, 0);
        let _ = server.disconnect(session);
        self.on_session_disconnected(session);
    }

    // Either PBO or the provider can finish first. Only consume the deferred
    // spawn when both approvals still belong to this admitted generation.
    pub(super) fn resume_pending_spawn<
        I: DatagramIo,
        N: ControlNotifier,
        A: MissAdmissionPolicy + RetireCommittedAdmission,
        C: ProcessedServices,
    >(
        &mut self,
        server: &mut ServerInputRuntime<I, N, A, C>,
        session: SessionId,
        journal: &Journal,
    ) {
        if server.is_session_admitted(session)
            && matches!(self.approved_for_spawn(session), Ok(true))
            && let Some(source) = self.pending_pbo_spawn.remove(&session)
        {
            if self
                .sessions
                .get(&session)
                .is_none_or(|s| s.world_object_id.is_none())
            {
                self.complete_world_spawn(server, session, source, journal);
            }
            if self
                .sessions
                .get(&session)
                .is_some_and(|s| s.client_state >= 9)
            {
                self.complete_world_entry_in_game(server, session, source, journal);
            }
        }
    }
}
