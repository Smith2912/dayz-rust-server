//! Explicit Rust-only reservation at a proven pending-entry miss.
//! A policy retains every reservation until commit or successful release.
use super::{HandshakeOwner, NewStateTwo, StartStateTwoError, StartedStateTwo};
use crate::SessionId;
use dayz_transport::{
    handshake_record::{HandlerOutput, PendingSelector, RecordMetadata},
    state_two::StateTwoBackend,
};
use std::net::SocketAddrV4;

/// Opaque policy-owned token, separate from session, peer and native identity.
#[derive(Debug, PartialEq, Eq)]
pub struct MissReservation {
    pub token: u64,
    pub pending: PendingSelector,
    /// Proposed metadata; the retained record may canonicalize auxiliary.
    pub metadata: RecordMetadata,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissPolicyError {
    pub code: u32,
}
#[derive(Debug, PartialEq, Eq)]
pub enum MissDecision {
    Disabled,
    Unavailable,
    Exhausted,
    Reserved(MissReservation),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedAdmission {
    pub source: SocketAddrV4,
    pub session: SessionId,
    pub pending: PendingSelector,
    pub metadata: RecordMetadata,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissPanicPhase {
    Reserve,
    Start,
    Commit,
    Release,
}
#[derive(Debug, PartialEq, Eq)]
pub struct MissPoison {
    pub phase: MissPanicPhase,
    pub source: SocketAddrV4,
    pub outstanding: Option<MissReservation>,
}

/// Reserve is called only for a confirmed miss. On commit/release failure the
/// policy must retain custody of that token until an explicit later resolution.
/// An error from commit must leave the reservation uncommitted and unpublished;
/// otherwise release after revocation is unsafe. A successful commit transfers
/// the reservation to the policy's session mapping. Tokens must uniquely identify
/// active reservations, and the policy must outlive and reconcile its committed
/// sessions. Session removal does not automatically retire that mapping.
pub trait MissAdmissionPolicy {
    fn reserve(
        &mut self,
        source: SocketAddrV4,
        input: &[u8],
    ) -> Result<MissDecision, MissPolicyError>;
    fn commit(
        &mut self,
        reservation: &MissReservation,
        retained: RetainedAdmission,
    ) -> Result<(), MissPolicyError>;
    fn release(&mut self, reservation: &MissReservation) -> Result<(), MissPolicyError>;
}

/// Policies supporting peer retirement reconcile their committed mapping
/// after the caller revokes the exact session. Absence is a no-op, and an
/// outstanding uncommitted reservation is outside this operation.
pub trait RetireCommittedAdmission: MissAdmissionPolicy {
    fn retire_committed(&mut self, session: SessionId) -> bool;
}

#[derive(Debug, PartialEq, Eq)]
pub enum MissFailure<E> {
    Poisoned(MissPanicPhase),
    Policy(MissPolicyError),
    Unavailable,
    Exhausted,
    Start {
        cause: StartStateTwoError<E>,
        release_error: Option<MissPolicyError>,
        outstanding: Option<MissReservation>,
    },
    Release {
        status: u32,
        error: MissPolicyError,
        outstanding: MissReservation,
    },
    Commit {
        error: MissPolicyError,
        revoked: bool,
        release_error: Option<MissPolicyError>,
        outstanding: Option<MissReservation>,
    },
    RetainedUnavailable {
        revoked: bool,
        release_error: Option<MissPolicyError>,
        outstanding: Option<MissReservation>,
    },
}

impl<K> HandshakeOwner<K> {
    /// Poison remains attached to this owner until it is explicitly retired.
    pub fn miss_poison(&self) -> Option<&MissPoison> {
        self.miss_poison.as_ref()
    }

    fn poison_miss<E>(
        &mut self,
        source: SocketAddrV4,
        phase: MissPanicPhase,
        outstanding: Option<MissReservation>,
    ) -> MissFailure<E> {
        self.miss_poison = Some(MissPoison {
            phase,
            source,
            outstanding,
        });
        MissFailure::Poisoned(phase)
    }

    fn release_miss<E>(
        &mut self,
        policy: &mut dyn MissAdmissionPolicy,
        source: SocketAddrV4,
        reservation: MissReservation,
    ) -> Result<Option<(MissPolicyError, MissReservation)>, MissFailure<E>> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            policy.release(&reservation)
        })) {
            Ok(Ok(())) => Ok(None),
            Ok(Err(error)) => Ok(Some((error, reservation))),
            Err(_) => Err(self.poison_miss(source, MissPanicPhase::Release, Some(reservation))),
        }
    }

    /// Caller must first prove established receive status 1 and a valid pending miss.
    pub(super) fn start_at_miss<B: StateTwoBackend<Key = K>>(
        &mut self,
        policy: &mut dyn MissAdmissionPolicy,
        source: SocketAddrV4,
        backend: &mut B,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<StartedStateTwo, MissFailure<B::Error>> {
        if let Some(poison) = &self.miss_poison {
            return Err(MissFailure::Poisoned(poison.phase));
        }
        let decision = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            policy.reserve(source, input)
        })) {
            Ok(value) => value.map_err(MissFailure::Policy)?,
            Err(_) => return Err(self.poison_miss(source, MissPanicPhase::Reserve, None)),
        };
        let reservation = match decision {
            MissDecision::Disabled => {
                return Ok(StartedStateTwo {
                    status: 1,
                    session: None,
                });
            }
            MissDecision::Unavailable => return Err(MissFailure::Unavailable),
            MissDecision::Exhausted => return Err(MissFailure::Exhausted),
            MissDecision::Reserved(r) => r,
        };
        let started = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.start_state_two(
                NewStateTwo {
                    source,
                    pending: reservation.pending,
                    metadata: reservation.metadata,
                },
                backend,
                input,
                output,
                count,
                result,
            )
        })) {
            Err(_) => {
                return Err(self.poison_miss(source, MissPanicPhase::Start, Some(reservation)));
            }
            Ok(Ok(started)) => started,
            Ok(Err(cause)) => {
                let released = self.release_miss(policy, source, reservation)?;
                let (release_error, outstanding) = match released {
                    Some((error, r)) => (Some(error), Some(r)),
                    None => (None, None),
                };
                return Err(MissFailure::Start {
                    cause,
                    release_error,
                    outstanding,
                });
            }
        };
        if let Some(id) = started.session {
            let valid = self.sessions.peer(id) == Some(std::net::SocketAddr::V4(source))
                && self.pending_for_source(source) == Some((reservation.pending, id));
            let retained = self.record(id).map(|record| RetainedAdmission {
                source,
                session: id,
                pending: reservation.pending,
                metadata: record.metadata,
            });
            if !valid || retained.is_none() {
                let revoked = self.remove(id).is_some();
                let released = if revoked {
                    self.release_miss(policy, source, reservation)?
                } else {
                    return Err(MissFailure::RetainedUnavailable {
                        revoked,
                        release_error: None,
                        outstanding: Some(reservation),
                    });
                };
                let (release_error, outstanding) = match released {
                    Some((error, r)) => (Some(error), Some(r)),
                    None => (None, None),
                };
                return Err(MissFailure::RetainedUnavailable {
                    revoked,
                    release_error,
                    outstanding,
                });
            }
            let committed = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                policy.commit(&reservation, retained.unwrap())
            })) {
                Ok(value) => value,
                Err(_) => {
                    return Err(self.poison_miss(
                        source,
                        MissPanicPhase::Commit,
                        Some(reservation),
                    ));
                }
            };
            if let Err(error) = committed {
                let revoked = self.remove(id).is_some();
                let released = if revoked {
                    self.release_miss(policy, source, reservation)?
                } else {
                    return Err(MissFailure::Commit {
                        error,
                        revoked,
                        release_error: None,
                        outstanding: Some(reservation),
                    });
                };
                let (release_error, outstanding) = match released {
                    Some((e, r)) => (Some(e), Some(r)),
                    None => (None, None),
                };
                return Err(MissFailure::Commit {
                    error,
                    revoked,
                    release_error,
                    outstanding,
                });
            }
        } else if let Some((error, outstanding)) = self.release_miss(policy, source, reservation)? {
            return Err(MissFailure::Release {
                status: started.status,
                error,
                outstanding,
            });
        }
        Ok(started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dayz_transport::{handshake_record::HandshakeRecord, state_two::StateTwoBackend};
    const META: RecordMetadata = RecordMetadata {
        association: 9,
        route: [1; 8],
        auxiliary: [2; 8],
    };
    fn source(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), port)
    }
    struct Policy {
        decision: Option<Result<MissDecision, MissPolicyError>>,
        commits: usize,
        releases: usize,
        fail_commit: bool,
        fail_release: bool,
    }
    impl MissAdmissionPolicy for Policy {
        fn reserve(&mut self, _: SocketAddrV4, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            self.decision.take().expect("one miss per fixture")
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            self.commits += 1;
            if self.fail_commit {
                Err(MissPolicyError { code: 2 })
            } else {
                Ok(())
            }
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            self.releases += 1;
            if self.fail_release {
                Err(MissPolicyError { code: 3 })
            } else {
                Ok(())
            }
        }
    }
    fn policy(decision: MissDecision) -> Policy {
        Policy {
            decision: Some(Ok(decision)),
            commits: 0,
            releases: 0,
            fail_commit: false,
            fail_release: false,
        }
    }
    fn reservation(selector: u16) -> MissReservation {
        MissReservation {
            token: 0x1234,
            pending: PendingSelector(selector),
            metadata: META,
        }
    }
    struct Backend {
        fail: bool,
        status: u64,
    }
    impl StateTwoBackend for Backend {
        type Key = ();
        type Error = &'static str;
        fn public_reply(&mut self, out: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
            out[0] = 42;
            *count = 1;
            if self.fail { Err("fake") } else { Ok(0) }
        }
        fn decode(&mut self, _: &mut [u8], _: &mut u64, _: u64) -> Result<u64, Self::Error> {
            Ok(0)
        }
        fn import(&mut self, out: &mut Option<()>, _: &[u8]) -> Result<u64, Self::Error> {
            *out = Some(());
            if self.fail {
                Err("fake")
            } else {
                Ok(self.status)
            }
        }
        fn reply(
            &mut self,
            _: &mut (),
            out: &mut [u8],
            count: &mut u64,
        ) -> Result<u64, Self::Error> {
            out[0] = 0x91;
            *count = 1;
            Ok(0)
        }
    }
    #[test]
    fn n159_disabled_unavailable_exhausted_and_policy_error_do_not_create() {
        for decision in [
            MissDecision::Disabled,
            MissDecision::Unavailable,
            MissDecision::Exhausted,
        ] {
            let expected = match decision {
                MissDecision::Disabled => 0,
                MissDecision::Unavailable => 1,
                MissDecision::Exhausted => 2,
                _ => unreachable!(),
            };
            let mut o = HandshakeOwner::<()>::new(2, 2).unwrap();
            let mut p = policy(decision);
            let mut b = Backend {
                fail: false,
                status: 0,
            };
            let mut out = [0; 8];
            let mut count = 8;
            let mut result = None;
            let r = o.start_at_miss(
                &mut p,
                source(1),
                &mut b,
                &[0xab, 0x20, 1],
                &mut out,
                &mut count,
                &mut result,
            );
            match expected {
                0 => assert_eq!(r.unwrap().status, 1),
                1 => assert!(matches!(r, Err(MissFailure::Unavailable))),
                2 => assert!(matches!(r, Err(MissFailure::Exhausted))),
                _ => unreachable!(),
            }
            assert_eq!((o.len(), p.commits, p.releases), (0, 0, 0));
        }
        let mut o = HandshakeOwner::<()>::new(1, 1).unwrap();
        let mut p = policy(MissDecision::Disabled);
        p.decision = Some(Err(MissPolicyError { code: 8 }));
        let mut b = Backend {
            fail: false,
            status: 0,
        };
        assert!(matches!(
            o.start_at_miss(
                &mut p,
                source(1),
                &mut b,
                &[],
                &mut [0; 8],
                &mut 8,
                &mut None
            ),
            Err(MissFailure::Policy(MissPolicyError { code: 8 }))
        ));
    }
    #[test]
    fn n159_start_failure_releases_once_and_retains_output_effects() {
        let mut o = HandshakeOwner::<()>::new(2, 2).unwrap();
        let mut p = policy(MissDecision::Reserved(reservation(3)));
        let mut b = Backend {
            fail: true,
            status: 0,
        };
        let mut out = [0; 8];
        let mut count = 8;
        let mut result = None;
        let r = o.start_at_miss(
            &mut p,
            source(1),
            &mut b,
            &[0, 0],
            &mut out,
            &mut count,
            &mut result,
        );
        assert!(matches!(
            r,
            Err(MissFailure::Start {
                release_error: None,
                outstanding: None,
                ..
            })
        ));
        assert_eq!((p.commits, p.releases, o.len()), (0, 1, 0));
        assert_eq!((out[0], count), (42, 1));
    }
    #[test]
    fn n159_commit_failure_revokes_only_new_and_preserves_partial_effects() {
        let mut o = HandshakeOwner::<()>::new(2, 2).unwrap();
        let existing = o
            .admit(
                source(2),
                PendingSelector(9),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: META,
                    reset_words: [0, 0],
                },
            )
            .unwrap();
        let mut p = policy(MissDecision::Reserved(reservation(3)));
        p.fail_commit = true;
        let mut b = Backend {
            fail: false,
            status: 0,
        };
        let mut out = [0; 8];
        let mut count = 8;
        let mut result = None;
        let r = o.start_at_miss(
            &mut p,
            source(1),
            &mut b,
            &[0xab, 0x20, 1],
            &mut out,
            &mut count,
            &mut result,
        );
        assert!(matches!(
            r,
            Err(MissFailure::Commit {
                revoked: true,
                release_error: None,
                outstanding: None,
                ..
            })
        ));
        assert_eq!((p.commits, p.releases, o.len()), (1, 1, 1));
        assert!(o.record(existing).is_some());
        assert_eq!((out[0], count), (0x91, 1));
        assert!(result.is_some());
    }
    #[test]
    fn n159_release_failure_retains_policy_token_and_never_claims_success() {
        let mut o = HandshakeOwner::<()>::new(1, 1).unwrap();
        let mut p = policy(MissDecision::Reserved(reservation(3)));
        p.fail_release = true;
        let mut b = Backend {
            fail: true,
            status: 0,
        };
        let mut out = [0; 8];
        let mut count = 8;
        let mut result = None;
        let r = o.start_at_miss(
            &mut p,
            source(1),
            &mut b,
            &[0xab, 0x20, 1],
            &mut out,
            &mut count,
            &mut result,
        );
        assert!(matches!(
            r,
            Err(MissFailure::Start {
                release_error: Some(MissPolicyError { code: 3 }),
                outstanding: Some(MissReservation { token: 0x1234, .. }),
                ..
            })
        ));
        assert_eq!((p.commits, p.releases, o.len()), (0, 1, 0));
    }
    #[test]
    fn n159_success_commits_retained_session_without_release() {
        let mut o = HandshakeOwner::<()>::new(1, 1).unwrap();
        let mut p = policy(MissDecision::Reserved(reservation(3)));
        let mut b = Backend {
            fail: false,
            status: 0,
        };
        let mut out = [0; 8];
        let mut count = 8;
        let mut result = None;
        let r = o
            .start_at_miss(
                &mut p,
                source(1),
                &mut b,
                &[0xab, 0x20, 1],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap();
        assert!(r.session.is_some());
        assert_eq!((p.commits, p.releases, o.len()), (1, 0, 1));
    }

    #[test]
    fn n159_numeric_failure_release_failure_keeps_unresolved_token() {
        let mut owner = HandshakeOwner::<()>::new(1, 1).unwrap();
        let mut policy = policy(MissDecision::Reserved(reservation(3)));
        policy.fail_release = true;
        let mut backend = Backend {
            fail: false,
            status: 7,
        };
        let mut output = [0; 8];
        let mut count = 8;
        let mut handler = None;
        let result = owner.start_at_miss(
            &mut policy,
            source(1),
            &mut backend,
            &[0xab, 0x20, 1],
            &mut output,
            &mut count,
            &mut handler,
        );
        assert!(matches!(
            result,
            Err(MissFailure::Release {
                status: 7,
                error: MissPolicyError { code: 3 },
                outstanding: MissReservation { token: 0x1234, .. }
            })
        ));
        assert_eq!((owner.len(), policy.commits, policy.releases), (0, 0, 1));
    }
    #[test]
    fn n159_owner_capacity_failure_releases_new_reservation_only() {
        let mut owner = HandshakeOwner::<()>::new(1, 1).unwrap();
        let prior = owner
            .admit(
                source(2),
                PendingSelector(9),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: META,
                    reset_words: [0, 0],
                },
            )
            .unwrap();
        let mut policy = policy(MissDecision::Reserved(reservation(3)));
        let mut backend = Backend {
            fail: false,
            status: 0,
        };
        let mut output = [0; 8];
        let mut count = 8;
        let mut handler = None;
        let result = owner
            .start_at_miss(
                &mut policy,
                source(1),
                &mut backend,
                &[0, 0],
                &mut output,
                &mut count,
                &mut handler,
            )
            .unwrap();
        assert_eq!(result.status, 2);
        assert!(result.session.is_none());
        assert_eq!((owner.len(), policy.commits, policy.releases), (1, 0, 1));
        assert!(owner.record(prior).is_some());
    }

    struct BoundaryPolicy {
        panic_at: Option<MissPanicPhase>,
        commits: usize,
        releases: usize,
        retained: Option<RetainedAdmission>,
    }
    impl MissAdmissionPolicy for BoundaryPolicy {
        fn reserve(&mut self, _: SocketAddrV4, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            if self.panic_at == Some(MissPanicPhase::Reserve) {
                panic!("reserve fixture");
            }
            Ok(MissDecision::Reserved(reservation(3)))
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            retained: RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            self.commits += 1;
            self.retained = Some(retained);
            if self.panic_at == Some(MissPanicPhase::Commit) {
                panic!("commit fixture");
            }
            Ok(())
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            self.releases += 1;
            if self.panic_at == Some(MissPanicPhase::Release) {
                panic!("release fixture");
            }
            Ok(())
        }
    }
    struct PanicBackend;
    impl StateTwoBackend for PanicBackend {
        type Key = ();
        type Error = &'static str;
        fn public_reply(&mut self, output: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
            output[0] = 77;
            *count = 1;
            panic!("backend fixture")
        }
        fn decode(&mut self, _: &mut [u8], _: &mut u64, _: u64) -> Result<u64, Self::Error> {
            unreachable!()
        }
        fn import(&mut self, _: &mut Option<()>, _: &[u8]) -> Result<u64, Self::Error> {
            unreachable!()
        }
        fn reply(&mut self, _: &mut (), _: &mut [u8], _: &mut u64) -> Result<u64, Self::Error> {
            unreachable!()
        }
    }
    #[test]
    fn n161_commit_receives_retained_metadata_not_proposal() {
        let mut o = HandshakeOwner::<()>::new(1, 1).unwrap();
        let mut p = BoundaryPolicy {
            panic_at: None,
            commits: 0,
            releases: 0,
            retained: None,
        };
        let mut b = Backend {
            fail: false,
            status: 0,
        };
        let mut output = [0; 8];
        let mut count = 8;
        let mut handler = None;
        let result = o
            .start_at_miss(
                &mut p,
                source(1),
                &mut b,
                &[0xab, 0x20, 1],
                &mut output,
                &mut count,
                &mut handler,
            )
            .unwrap();
        let retained = p.retained.unwrap();
        assert_eq!(
            (retained.source, retained.session, retained.pending),
            (source(1), result.session.unwrap(), PendingSelector(3))
        );
        assert_eq!(
            retained.metadata,
            o.record(retained.session).unwrap().metadata
        );
        assert_ne!(retained.metadata.auxiliary, META.auxiliary);
        assert_eq!(
            retained.metadata.auxiliary,
            dayz_transport::handshake_record::HandshakePeer::from_ipv4(source(1)).0
        );
    }
    #[test]
    fn n161_panics_poison_custody_and_never_retry_callbacks() {
        for phase in [
            MissPanicPhase::Reserve,
            MissPanicPhase::Start,
            MissPanicPhase::Commit,
            MissPanicPhase::Release,
        ] {
            let mut o = HandshakeOwner::<()>::new(1, 1).unwrap();
            let mut p = BoundaryPolicy {
                panic_at: Some(phase),
                commits: 0,
                releases: 0,
                retained: None,
            };
            let mut b = Backend {
                fail: phase == MissPanicPhase::Release,
                status: 0,
            };
            let mut panic_backend = PanicBackend;
            let mut output = [0; 8];
            let mut count = 8;
            let mut handler = None;
            let input: &[u8] = if phase == MissPanicPhase::Start || phase == MissPanicPhase::Release
            {
                &[0, 0]
            } else {
                &[0xab, 0x20, 1]
            };
            let error = if phase == MissPanicPhase::Start {
                o.start_at_miss(
                    &mut p,
                    source(1),
                    &mut panic_backend,
                    input,
                    &mut output,
                    &mut count,
                    &mut handler,
                )
                .unwrap_err()
            } else {
                o.start_at_miss(
                    &mut p,
                    source(1),
                    &mut b,
                    input,
                    &mut output,
                    &mut count,
                    &mut handler,
                )
                .unwrap_err()
            };
            assert_eq!(error, MissFailure::Poisoned(phase));
            let poison = o.miss_poison().unwrap();
            assert_eq!((poison.phase, poison.source), (phase, source(1)));
            assert_eq!(
                poison.outstanding.as_ref().map(|r| r.token),
                if phase == MissPanicPhase::Reserve {
                    None
                } else {
                    Some(0x1234)
                }
            );
            assert_eq!(
                o.len(),
                usize::from(phase == MissPanicPhase::Start || phase == MissPanicPhase::Commit)
            );
            assert_eq!(p.releases, usize::from(phase == MissPanicPhase::Release));
            if phase == MissPanicPhase::Start {
                assert_eq!((output[0], count), (77, 1));
            }
            if phase == MissPanicPhase::Commit {
                assert_eq!((output[0], count), (0x91, 1));
                assert!(handler.is_some());
            }
            let prior = (p.commits, p.releases);
            assert_eq!(
                o.start_at_miss(
                    &mut p,
                    source(2),
                    &mut b,
                    input,
                    &mut output,
                    &mut count,
                    &mut handler
                ),
                Err(MissFailure::Poisoned(phase))
            );
            assert_eq!((p.commits, p.releases), prior);
        }
    }
}
