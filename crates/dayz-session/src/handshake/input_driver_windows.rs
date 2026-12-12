//! One serialized positive-datagram attempt through the actual input manager.
//! An outer successful attempt is not service, authentication, or delivery success.
use super::{
    WindowsHandshakeCrypto,
    manager_windows::{
        ControlNotifier, ManagerConsumers, ManagerResult, ManagerResultRef, ProcessedServices,
        ReplySink, WindowsInputManager,
    },
    miss_admission::{MissAdmissionPolicy, MissPanicPhase},
};
use dayz_transport::{ReceiveError, ReceiveOutcome, WindowsReceiver};
use std::net::SocketAddrV4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramPoll {
    Received { source: SocketAddrV4, length: usize },
    WouldBlock,
    ZeroLengthDatagram,
}

pub trait DatagramIo: ReplySink {
    type ReceiveError;
    fn receive(&mut self, storage: &mut [u8; 2047]) -> Result<DatagramPoll, Self::ReceiveError>;
}

impl DatagramIo for WindowsReceiver {
    type ReceiveError = ReceiveError;
    fn receive(&mut self, storage: &mut [u8; 2047]) -> Result<DatagramPoll, ReceiveError> {
        match WindowsReceiver::receive(self, storage)? {
            ReceiveOutcome::Received(datagram) => Ok(DatagramPoll::Received {
                source: datagram.source(),
                length: datagram.bytes().len(),
            }),
            ReceiveOutcome::WouldBlock => Ok(DatagramPoll::WouldBlock),
            ReceiveOutcome::ZeroLengthDatagram => Ok(DatagramPoll::ZeroLengthDatagram),
        }
    }
}

/// Reusable caller-owned raw storage; bytes are meaningful only for an attempt.
pub struct InputBuffers {
    pub input: [u8; 2047],
    pub output: [u8; 2048],
    pub count: u64,
}
impl InputBuffers {
    pub fn new() -> Self {
        Self {
            input: [0; 2047],
            output: [0; 2048],
            count: 0,
        }
    }
}
impl Default for InputBuffers {
    fn default() -> Self {
        Self::new()
    }
}

/// Inline storage avoids allocating a box for each positive packet. Private
/// fields ensure a manager result exists exactly for a positive receipt.
#[must_use = "Inspect the receipt and inner manager result; an attempt is not service success"]
pub struct DriverPoll<N: ControlNotifier, I: ReplySink, C: ProcessedServices> {
    receipt: DatagramPoll,
    result: Option<ManagerResult<N, I, C>>,
}

pub type DriverParts<N, I, C> = (DatagramPoll, Option<ManagerResult<N, I, C>>);
pub type DriverResult<N, I, C> =
    Result<DriverPoll<N, I, C>, DriverReceiveError<<I as DatagramIo>::ReceiveError>>;

impl<N: ControlNotifier, I: ReplySink, C: ProcessedServices> DriverPoll<N, I, C> {
    pub fn receipt(&self) -> DatagramPoll {
        self.receipt
    }
    pub fn into_parts(self) -> DriverParts<N, I, C> {
        (self.receipt, self.result)
    }
}

/// Zero-copy equivalent of `DriverPoll` borrowing `GameMessage` payload bytes from `InputBuffers`.
#[must_use = "Inspect the receipt and inner manager result; an attempt is not service success"]
pub struct DriverPollRef<'a, N: ControlNotifier, I: ReplySink, C: ProcessedServices> {
    receipt: DatagramPoll,
    result: Option<ManagerResultRef<'a, N, I, C>>,
}

pub type DriverPartsRef<'a, N, I, C> = (DatagramPoll, Option<ManagerResultRef<'a, N, I, C>>);
pub type DriverResultRef<'a, N, I, C> =
    Result<DriverPollRef<'a, N, I, C>, DriverReceiveError<<I as DatagramIo>::ReceiveError>>;

impl<'a, N: ControlNotifier, I: ReplySink, C: ProcessedServices> DriverPollRef<'a, N, I, C> {
    pub fn receipt(&self) -> DatagramPoll {
        self.receipt
    }
    pub fn into_parts(self) -> DriverPartsRef<'a, N, I, C> {
        (self.receipt, self.result)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DriverReceiveError<E> {
    /// No receive was attempted; retain the poisoned owner and original policy.
    AdmissionPoisoned(MissPanicPhase),
    Receive(E),
    InvalidReceivedExtent {
        length: usize,
    },
}

pub struct WindowsInputDriver<I = WindowsReceiver> {
    io: I,
}
impl<I> WindowsInputDriver<I> {
    pub fn new(io: I) -> Self {
        Self { io }
    }
    pub fn io(&self) -> &I {
        &self.io
    }
    pub fn io_mut(&mut self) -> &mut I {
        &mut self.io
    }
    pub fn into_io(self) -> I {
        self.io
    }
}
type NextDatagramOutcome<E> =
    Result<Result<(SocketAddrV4, usize), DatagramPoll>, DriverReceiveError<E>>;

impl<I: DatagramIo> WindowsInputDriver<I> {
    fn receive_next_datagram<N: ControlNotifier>(
        &mut self,
        manager: &WindowsInputManager<N>,
        buffers: &mut InputBuffers,
    ) -> NextDatagramOutcome<I::ReceiveError> {
        // An uncertain reservation must not consume another datagram or mutate
        // reusable buffers before the existing manager-level poison refusal.
        if let Some(poison) = manager.owner().miss_poison() {
            return Err(DriverReceiveError::AdmissionPoisoned(poison.phase));
        }
        let (source, length) = match self
            .io
            .receive(&mut buffers.input)
            .map_err(DriverReceiveError::Receive)?
        {
            DatagramPoll::WouldBlock => return Ok(Err(DatagramPoll::WouldBlock)),
            DatagramPoll::ZeroLengthDatagram => {
                return Ok(Err(DatagramPoll::ZeroLengthDatagram));
            }
            DatagramPoll::Received { source, length } => (source, length),
        };
        if length == 0 || length > buffers.input.len() {
            return Err(DriverReceiveError::InvalidReceivedExtent { length });
        }
        Ok(Ok((source, length)))
    }

    pub fn poll_once<N: ControlNotifier, C: ProcessedServices, A: MissAdmissionPolicy>(
        &mut self,
        manager: &mut WindowsInputManager<N>,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        policy: &mut A,
        processed: &mut C,
        buffers: &mut InputBuffers,
    ) -> DriverResult<N, I, C> {
        let (source, length) = match self.receive_next_datagram(manager, buffers)? {
            Ok(pair) => pair,
            Err(receipt) => {
                return Ok(DriverPoll {
                    receipt,
                    result: None,
                });
            }
        };
        let input = &buffers.input[..length];
        buffers.count = buffers.output.len() as u64;
        let result = manager.process_with_policy(
            source,
            policy,
            crypto,
            input,
            &mut buffers.output,
            &mut buffers.count,
            ManagerConsumers {
                reply: &mut self.io,
                processed,
            },
        );
        Ok(DriverPoll {
            receipt: DatagramPoll::Received { source, length },
            result: Some(result),
        })
    }

    /// Zero-copy equivalent of `poll_once`: `GameMessage` payload borrows directly from `buffers.output`.
    pub fn poll_once_borrowed<'a, N: ControlNotifier, C: ProcessedServices, A: MissAdmissionPolicy>(
        &mut self,
        manager: &mut WindowsInputManager<N>,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        policy: &mut A,
        processed: &mut C,
        buffers: &'a mut InputBuffers,
    ) -> DriverResultRef<'a, N, I, C> {
        let (source, length) = match self.receive_next_datagram(manager, buffers)? {
            Ok(pair) => pair,
            Err(receipt) => {
                return Ok(DriverPollRef {
                    receipt,
                    result: None,
                });
            }
        };
        let input = &buffers.input[..length];
        buffers.count = buffers.output.len() as u64;
        let result = manager.process_with_policy_borrowed(
            source,
            policy,
            crypto,
            input,
            &mut buffers.output,
            &mut buffers.count,
            ManagerConsumers {
                reply: &mut self.io,
                processed,
            },
        );
        Ok(DriverPollRef {
            receipt: DatagramPoll::Received { source, length },
            result: Some(result),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        handshake::{
            HandshakeOwner, InputError, PendingAdmission, PendingDispatchError, PendingSelector,
            dispatch_windows::tests::{metadata, rsa, source},
            manager_windows::{
                ControlValues, ManagerCause, ManagerControl, ManagerError, ManagerPhase,
                OutputDisposition, UnavailableProcessedServices,
            },
            miss_admission::{
                MissAdmissionPolicy, MissDecision, MissFailure, MissPolicyError, MissReservation,
            },
        },
        outer_association::OuterAssociations,
    };
    use dayz_transport::{
        RawSendOutcome, control_event_windows::OwnedControlEvent,
        peer_keys_windows::PeerKeyProvider, receive_crypto_windows::HashMode,
        rsa_public_windows::RsaBindingProvider,
    };

    struct FakeIo {
        poll: Result<DatagramPoll, &'static str>,
        reply: Result<RawSendOutcome, &'static str>,
        reads: usize,
        sends: usize,
        sent_len: usize,
        sent_source: Option<SocketAddrV4>,
    }
    impl ReplySink for FakeIo {
        type Error = &'static str;
        fn submit(
            &mut self,
            source: SocketAddrV4,
            bytes: &[u8],
        ) -> Result<RawSendOutcome, Self::Error> {
            self.sends += 1;
            self.sent_len = bytes.len();
            self.sent_source = Some(source);
            self.reply
        }
    }
    impl DatagramIo for FakeIo {
        type ReceiveError = &'static str;
        fn receive(
            &mut self,
            storage: &mut [u8; 2047],
        ) -> Result<DatagramPoll, Self::ReceiveError> {
            self.reads += 1;
            storage[0] = 0;
            storage[1] = 0;
            self.poll
        }
    }
    struct Policy {
        calls: usize,
        fail: bool,
        ptr: *const u8,
        admit: PendingAdmission,
    }
    impl MissAdmissionPolicy for Policy {
        fn reserve(
            &mut self,
            source: SocketAddrV4,
            bytes: &[u8],
        ) -> Result<MissDecision, MissPolicyError> {
            self.calls += 1;
            assert_eq!(source, super::tests::source(1));
            assert_eq!(bytes, &[0, 0]);
            assert_eq!(bytes.as_ptr(), self.ptr);
            if self.fail {
                return Err(MissPolicyError { code: 7 });
            }
            Ok(match self.admit {
                PendingAdmission::Disabled => MissDecision::Disabled,
                PendingAdmission::Enabled { pending, metadata } => {
                    MissDecision::Reserved(MissReservation {
                        token: 1,
                        pending,
                        metadata,
                    })
                }
            })
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            Ok(())
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            Ok(())
        }
    }
    fn io(
        poll: Result<DatagramPoll, &'static str>,
        reply: Result<RawSendOutcome, &'static str>,
    ) -> FakeIo {
        FakeIo {
            poll,
            reply,
            reads: 0,
            sends: 0,
            sent_len: 0,
            sent_source: None,
        }
    }
    fn manager() -> WindowsInputManager<OwnedControlEvent> {
        WindowsInputManager::new(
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
        )
    }
    fn policy(buffers: &InputBuffers, fail: bool) -> Policy {
        Policy {
            calls: 0,
            fail,
            ptr: buffers.input.as_ptr(),
            admit: PendingAdmission::Enabled {
                pending: PendingSelector(11),
                metadata: metadata(101),
            },
        }
    }

    #[test]
    fn nonpositive_errors_invalid_extents_and_policy_fail_before_manager() {
        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
        let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
        let mut manager = manager();
        let mut services = UnavailableProcessedServices;
        let cases = [
            Ok(DatagramPoll::WouldBlock),
            Ok(DatagramPoll::ZeroLengthDatagram),
            Err("receive"),
            Ok(DatagramPoll::Received {
                source: source(1),
                length: 0,
            }),
            Ok(DatagramPoll::Received {
                source: source(1),
                length: 2048,
            }),
            Ok(DatagramPoll::Received {
                source: source(1),
                length: 2,
            }),
        ];
        for (index, poll) in cases.into_iter().enumerate() {
            let mut driver = WindowsInputDriver::new(io(poll, Ok(RawSendOutcome::WouldBlock)));
            let mut buffers = InputBuffers::new();
            buffers.input.fill(0xa5);
            buffers.output.fill(0xee);
            buffers.count = 37;
            let mut admission = policy(&buffers, true);
            let result = driver.poll_once(
                &mut manager,
                &mut crypto,
                &mut admission,
                &mut services,
                &mut buffers,
            );
            match index {
                0 | 1 => {
                    let poll = result.unwrap();
                    assert_eq!(
                        poll.receipt(),
                        if index == 0 {
                            DatagramPoll::WouldBlock
                        } else {
                            DatagramPoll::ZeroLengthDatagram
                        }
                    );
                    assert!(poll.into_parts().1.is_none());
                }
                2 => assert!(matches!(
                    result,
                    Err(DriverReceiveError::Receive("receive"))
                )),
                3 => assert!(matches!(
                    result,
                    Err(DriverReceiveError::InvalidReceivedExtent { length: 0 })
                )),
                4 => assert!(matches!(
                    result,
                    Err(DriverReceiveError::InvalidReceivedExtent { length: 2048 })
                )),
                _ => {
                    let (_, inner) = result.unwrap().into_parts();
                    assert!(matches!(
                        inner.unwrap(),
                        Err(ManagerError {
                            cause: ManagerCause::Input(InputError::Pending(
                                PendingDispatchError::Miss(MissFailure::Policy(MissPolicyError {
                                    code: 7
                                }))
                            )),
                            ..
                        })
                    ));
                }
            }
            assert_eq!(buffers.input[0], 0);
            assert_eq!(buffers.output, [0xee; 2048]);
            if index != 5 {
                assert_eq!(buffers.count, 37);
            }
            assert_eq!(driver.io().reads, 1);
            assert_eq!(driver.io().sends, 0);
            assert_eq!(admission.calls, usize::from(index == 5));
            assert_eq!(manager.owner().len(), 0);
        }
    }

    #[test]
    fn positive_real_manager_preserves_reply_outcomes_and_entry() {
        let rsa = rsa();
        let public = RsaBindingProvider::new(1).unwrap();
        for reply in [
            Ok(RawSendOutcome::Positive { bytes: 1 }),
            Ok(RawSendOutcome::WouldBlock),
            Err("send"),
        ] {
            let mut peers = PeerKeyProvider::new(1, HashMode::Reusable).unwrap();
            let mut crypto = WindowsHandshakeCrypto::new(&rsa, &public, &mut peers);
            let mut manager = manager();
            let mut services = UnavailableProcessedServices;
            let mut buffers = InputBuffers::new();
            buffers.output.fill(0xee);
            buffers.count = 11;
            let mut admission = policy(&buffers, false);
            let mut driver = WindowsInputDriver::new(io(
                Ok(DatagramPoll::Received {
                    source: source(1),
                    length: 2,
                }),
                reply,
            ));
            let poll = driver
                .poll_once(
                    &mut manager,
                    &mut crypto,
                    &mut admission,
                    &mut services,
                    &mut buffers,
                )
                .unwrap();
            let (
                DatagramPoll::Received {
                    source: actual,
                    length: received_bytes,
                },
                Some(result),
            ) = poll.into_parts()
            else {
                panic!("expected attempt")
            };
            assert_eq!(actual, source(1));
            assert_eq!(received_bytes, 2);
            assert_eq!(admission.calls, 1);
            assert_eq!(driver.io().reads, 1);
            assert_eq!(driver.io().sends, 1);
            assert_eq!(driver.io().sent_source, Some(source(1)));
            assert_eq!(driver.io().sent_len as u64, buffers.count);
            assert!(buffers.count > 24);
            assert_eq!(manager.owner().len(), 1);
            assert_eq!(manager.owner().pending_len(), 1);
            match reply {
                Ok(expected) => assert_eq!(
                    result.unwrap().disposition,
                    OutputDisposition::Reply(expected)
                ),
                Err(error) => {
                    let failed = result.unwrap_err();
                    assert_eq!(failed.phase, ManagerPhase::WrapperReady);
                    assert_eq!(failed.cause, ManagerCause::Reply(error));
                }
            }
        }
    }

    // N159 exercises the real driver -> manager -> dispatch route with in-memory
    // I/O and a test-only state-two backend; no socket or crypto provider opens.
    #[derive(Default)]
    struct N159Backend {
        calls: usize,
        status: u64,
        trace: Option<std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>>,
    }
    impl dayz_transport::state_two::StateTwoBackend for N159Backend {
        type Key = dayz_transport::peer_keys_windows::OwnedPeerKey;
        type Error = dayz_transport::state_two_windows::StateTwoCryptoError;
        fn public_reply(&mut self, out: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
            self.calls += 1;
            if let Some(trace) = &self.trace {
                trace.borrow_mut().push("start");
            }
            out[0] = 0x42;
            *count = 1;
            Ok(self.status)
        }
        fn decode(&mut self, _: &mut [u8], _: &mut u64, _: u64) -> Result<u64, Self::Error> {
            panic!("unexpected decode")
        }
        fn import(&mut self, _: &mut Option<Self::Key>, _: &[u8]) -> Result<u64, Self::Error> {
            panic!("unexpected import")
        }
        fn reply(
            &mut self,
            _: &mut Self::Key,
            _: &mut [u8],
            _: &mut u64,
        ) -> Result<u64, Self::Error> {
            panic!("unexpected reply")
        }
    }
    #[derive(Default)]
    struct N159Notifier;
    impl super::super::manager_windows::ControlNotifier for N159Notifier {
        type Error = ();
        fn signal(&mut self) -> Result<(), ()> {
            Ok(())
        }
    }
    struct N159Policy {
        reserves: usize,
        commits: usize,
        releases: usize,
        decision: Option<MissDecision>,
        reserve_fails: bool,
        panic_on_reserve: bool,
        commit_fails: bool,
        release_fails: bool,
        trace: Option<std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>>,
    }
    impl MissAdmissionPolicy for N159Policy {
        fn reserve(&mut self, _: SocketAddrV4, _: &[u8]) -> Result<MissDecision, MissPolicyError> {
            self.reserves += 1;
            if self.panic_on_reserve {
                panic!("reserve fixture");
            }
            if let Some(trace) = &self.trace {
                trace.borrow_mut().push("reserve");
            }
            if self.reserve_fails {
                Err(MissPolicyError { code: 8 })
            } else {
                Ok(self.decision.take().expect("one miss per fixture"))
            }
        }
        fn commit(
            &mut self,
            _: &MissReservation,
            _: super::super::miss_admission::RetainedAdmission,
        ) -> Result<(), MissPolicyError> {
            self.commits += 1;
            if let Some(trace) = &self.trace {
                trace.borrow_mut().push("commit");
            }
            if self.commit_fails {
                Err(MissPolicyError { code: 2 })
            } else {
                Ok(())
            }
        }
        fn release(&mut self, _: &MissReservation) -> Result<(), MissPolicyError> {
            self.releases += 1;
            if let Some(trace) = &self.trace {
                trace.borrow_mut().push("release");
            }
            if self.release_fails {
                Err(MissPolicyError { code: 3 })
            } else {
                Ok(())
            }
        }
    }
    fn n159_policy(decision: MissDecision) -> N159Policy {
        N159Policy {
            reserves: 0,
            commits: 0,
            releases: 0,
            decision: Some(decision),
            reserve_fails: false,
            panic_on_reserve: false,
            commit_fails: false,
            release_fails: false,
            trace: None,
        }
    }
    fn n159_reserved(selector: u16) -> MissDecision {
        MissDecision::Reserved(MissReservation {
            token: 23,
            pending: PendingSelector(selector),
            metadata: metadata(101),
        })
    }
    fn n159_manager(
        owner: HandshakeOwner<dayz_transport::peer_keys_windows::OwnedPeerKey>,
    ) -> WindowsInputManager<N159Notifier> {
        WindowsInputManager::new(
            owner,
            OuterAssociations::new(256, 2).unwrap(),
            ManagerControl {
                state: 0,
                flag: false,
                timer_bits: 0,
            },
            ControlValues {
                client: 0,
                server: 0,
            },
            N159Notifier,
        )
    }
    fn n159_poll(
        manager: &mut WindowsInputManager<N159Notifier>,
        policy: &mut N159Policy,
        backend: &mut N159Backend,
        buffers: &mut InputBuffers,
    ) -> super::DriverParts<N159Notifier, FakeIo, UnavailableProcessedServices> {
        let mut crypto = WindowsHandshakeCrypto::with_fake_state_two(backend);
        let mut driver = WindowsInputDriver::new(io(
            Ok(DatagramPoll::Received {
                source: source(1),
                length: 2,
            }),
            Ok(RawSendOutcome::WouldBlock),
        ));
        let mut services = UnavailableProcessedServices;
        driver
            .poll_once(manager, &mut crypto, policy, &mut services, buffers)
            .unwrap()
            .into_parts()
    }
    #[test]
    fn n159_actual_driver_new_then_existing_pending_reserves_once() {
        let mut m = n159_manager(HandshakeOwner::new(2, 2).unwrap());
        let mut p = n159_policy(n159_reserved(11));
        let mut b = N159Backend::default();
        let mut buf = InputBuffers::new();
        let (_, first) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(first.unwrap().is_ok());
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len()),
            (1, 1, 0, 1)
        );
        let (selector, id) = m
            .owner()
            .pending_for_source(source(1))
            .expect("retained pending");
        assert_eq!(selector, PendingSelector(11));
        let record = m.owner().record(id).expect("retained record");
        assert_eq!(record.metadata.association, 101);
        assert_eq!(record.metadata.route, metadata(101).route);
        assert_eq!(record.metadata.auxiliary, [127, 0, 0, 1, 1, 0, 0, 0]);
        let (_, second) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(second.unwrap().is_ok());
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len(), b.calls),
            (1, 1, 0, 1, 2)
        );
    }
    #[test]
    fn n159_actual_driver_commit_failure_preserves_other_owner_and_effects() {
        use dayz_transport::handshake_record::HandshakeRecord;
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let old = owner
            .admit(
                source(2),
                PendingSelector(22),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: metadata(202),
                    reset_words: [0, 0],
                },
            )
            .ok()
            .expect("fixture admission");
        let mut m = n159_manager(owner);
        let mut p = n159_policy(n159_reserved(11));
        p.commit_fails = true;
        let trace = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        p.trace = Some(trace.clone());
        let mut b = N159Backend::default();
        b.trace = Some(trace.clone());
        let mut buf = InputBuffers::new();
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        let e = r.unwrap().unwrap_err();
        assert!(matches!(
            e.cause,
            ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
                MissFailure::Commit {
                    revoked: true,
                    release_error: None,
                    outstanding: None,
                    ..
                }
            )))
        ));
        assert!(e.handler.is_some());
        assert_eq!((buf.output[0], buf.count), (0x42, 1));
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len()),
            (1, 1, 1, 1)
        );
        assert!(m.owner().record(old).is_some());
        assert_eq!(&*trace.borrow(), &["reserve", "start", "commit", "release"]);
    }
    #[test]
    fn n159_actual_driver_disabled_unavailable_exhausted_do_not_create() {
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
            let mut m = n159_manager(HandshakeOwner::new(2, 2).unwrap());
            let mut p = n159_policy(decision);
            let mut b = N159Backend::default();
            let mut buf = InputBuffers::new();
            let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
            match expected {
                0 => assert!(r.unwrap().is_ok()),
                1 => assert!(matches!(
                    r.unwrap(),
                    Err(ManagerError {
                        cause: ManagerCause::Input(InputError::Pending(
                            PendingDispatchError::Miss(MissFailure::Unavailable)
                        )),
                        ..
                    })
                )),
                2 => assert!(matches!(
                    r.unwrap(),
                    Err(ManagerError {
                        cause: ManagerCause::Input(InputError::Pending(
                            PendingDispatchError::Miss(MissFailure::Exhausted)
                        )),
                        ..
                    })
                )),
                _ => unreachable!(),
            };
            assert_eq!(
                (p.reserves, p.commits, p.releases, m.owner().len(), b.calls),
                (1, 0, 0, 0, 0)
            );
        }
    }
    #[test]
    fn n159_actual_driver_orphan_and_broken_rows_never_reserve() {
        use dayz_transport::handshake_record::HandshakeRecord;
        for orphan in [false, true] {
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            owner
                .admit(
                    source(1),
                    PendingSelector(11),
                    HandshakeRecord {
                        state: 2,
                        key: None,
                        metadata: metadata(101),
                        reset_words: [0, 0],
                    },
                )
                .ok()
                .expect("fixture admission");
            if orphan {
                owner.bindings.pending.clear()
            } else {
                owner.bindings.pending[0].selector = PendingSelector(99)
            }
            let mut m = n159_manager(owner);
            let mut p = n159_policy(n159_reserved(12));
            let mut b = N159Backend::default();
            let mut buf = InputBuffers::new();
            let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
            assert!(matches!(
                r.unwrap(),
                Err(ManagerError {
                    cause: ManagerCause::Input(InputError::Pending(
                        PendingDispatchError::BindingUnavailable
                    )),
                    ..
                })
            ));
            assert_eq!((p.reserves, m.owner().len(), b.calls), (0, 1, 0));
        }
    }

    #[test]
    fn n159_actual_driver_established_missing_key_never_reserves() {
        use crate::handshake::Selection;
        use dayz_transport::handshake_record::{
            EstablishedAssociation, HandshakePeer, HandshakeRecord,
        };
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let id = owner
            .admit(
                source(1),
                PendingSelector(11),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: metadata(101),
                    reset_words: [0, 0],
                },
            )
            .ok()
            .expect("fixture admission");
        let selected = Selection {
            id,
            peer: HandshakePeer::from_ipv4(source(1)),
            pending: PendingSelector(11),
        };
        owner
            .bindings
            .associate(selected, EstablishedAssociation(101))
            .unwrap();
        owner.bindings.remove_pending(selected).unwrap();
        let mut m = n159_manager(owner);
        let mut p = n159_policy(n159_reserved(12));
        let mut b = N159Backend::default();
        let mut buf = InputBuffers::new();
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(matches!(
            r.unwrap(),
            Err(ManagerError {
                cause: ManagerCause::Input(InputError::Receive(
                    super::super::OwnerReceiveError::MissingKey
                )),
                ..
            })
        ));
        assert_eq!((p.reserves, m.owner().len(), b.calls), (0, 1, 0));
    }
    #[test]
    fn n159_actual_driver_policy_error_and_start_status_keep_partial_output() {
        let mut m = n159_manager(HandshakeOwner::new(2, 2).unwrap());
        let mut p = n159_policy(n159_reserved(11));
        p.reserve_fails = true;
        let mut b = N159Backend::default();
        let mut buf = InputBuffers::new();
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(matches!(
            r.unwrap(),
            Err(ManagerError {
                cause: ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
                    MissFailure::Policy(MissPolicyError { code: 8 })
                ))),
                ..
            })
        ));
        assert_eq!(
            (p.reserves, p.releases, m.owner().len(), b.calls),
            (1, 0, 0, 0)
        );
        p.reserve_fails = false;
        b.status = 7;
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(r.is_some());
        assert_eq!((buf.output[0], buf.count), (0x42, 1));
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len()),
            (2, 0, 1, 0)
        );
    }
    #[test]
    fn n159_actual_driver_failed_release_returns_outstanding_token() {
        let mut m = n159_manager(HandshakeOwner::new(2, 2).unwrap());
        let mut p = n159_policy(n159_reserved(11));
        p.commit_fails = true;
        p.release_fails = true;
        let mut b = N159Backend::default();
        let mut buf = InputBuffers::new();
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(matches!(
            r.unwrap(),
            Err(ManagerError {
                cause: ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
                    MissFailure::Commit {
                        revoked: true,
                        release_error: Some(MissPolicyError { code: 3 }),
                        outstanding: Some(MissReservation { token: 23, .. }),
                        ..
                    }
                ))),
                ..
            })
        ));
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len()),
            (1, 1, 1, 0)
        );
        assert_eq!((buf.output[0], buf.count), (0x42, 1));
    }

    #[test]
    fn n159_actual_driver_selector_collision_releases_only_new_reservation() {
        use dayz_transport::handshake_record::HandshakeRecord;
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let old = owner
            .admit(
                source(2),
                PendingSelector(11),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: metadata(202),
                    reset_words: [0, 0],
                },
            )
            .ok()
            .expect("fixture admission");
        let mut m = n159_manager(owner);
        let mut p = n159_policy(n159_reserved(11));
        let mut b = N159Backend::default();
        let mut buf = InputBuffers::new();
        let (_, r) = n159_poll(&mut m, &mut p, &mut b, &mut buf);
        assert!(matches!(
            r.unwrap(),
            Err(ManagerError {
                cause: ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
                    MissFailure::Start {
                        release_error: None,
                        outstanding: None,
                        ..
                    }
                ))),
                ..
            })
        ));
        assert_eq!(
            (p.reserves, p.commits, p.releases, m.owner().len(), b.calls),
            (1, 0, 1, 1, 0)
        );
        assert!(m.owner().record(old).is_some());
    }

    struct N160PacketIo {
        bytes: Vec<u8>,
        sends: usize,
    }
    impl ReplySink for N160PacketIo {
        type Error = &'static str;
        fn submit(&mut self, _: SocketAddrV4, _: &[u8]) -> Result<RawSendOutcome, Self::Error> {
            self.sends += 1;
            Ok(RawSendOutcome::WouldBlock)
        }
    }
    impl DatagramIo for N160PacketIo {
        type ReceiveError = &'static str;
        fn receive(
            &mut self,
            storage: &mut [u8; 2047],
        ) -> Result<DatagramPoll, Self::ReceiveError> {
            storage[..self.bytes.len()].copy_from_slice(&self.bytes);
            Ok(DatagramPoll::Received {
                source: source(1),
                length: self.bytes.len(),
            })
        }
    }

    #[test]
    fn n160_established_real_crypto_paths_never_reserve_or_replace_owner() {
        use crate::handshake::{InputContinuation, Selection};
        use dayz_transport::{
            handshake_record::{EstablishedAssociation, HandshakePeer, HandshakeRecord},
            local_receive::LocalReceivePath,
            processed_envelope::EnvelopeDecision,
        };
        for (mode, state) in [
            (HashMode::Ephemeral, 5),
            (HashMode::Ephemeral, 6),
            (HashMode::Reusable, 5),
            (HashMode::Reusable, 6),
        ] {
            let mut keys = PeerKeyProvider::new(2, mode).unwrap();
            let mut sender = None;
            assert_eq!(keys.generate(&mut sender), 0);
            let mut sender = sender.unwrap();
            let mut material = [0; 72];
            let mut material_count = 72;
            assert_eq!(
                sender.write_material(&mut material, &mut material_count),
                Ok(0)
            );
            let mut receiver = None;
            assert_eq!(
                keys.import(&material[..material_count as usize], &mut receiver),
                0
            );
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            let id = owner
                .admit(
                    source(1),
                    PendingSelector(11),
                    HandshakeRecord {
                        state,
                        key: receiver,
                        metadata: metadata(101),
                        reset_words: [7, 8],
                    },
                )
                .ok()
                .unwrap();
            let selected = Selection {
                id,
                peer: HandshakePeer::from_ipv4(source(1)),
                pending: PendingSelector(11),
            };
            owner
                .bindings
                .associate(selected, EstablishedAssociation(101))
                .unwrap();
            owner.bindings.remove_pending(selected).unwrap();
            let mut manager = n159_manager(owner);
            let mut policy = n159_policy(n159_reserved(12));
            let mut backend = N159Backend::default();
            let mut frame = [0u8; 24];
            frame[0] = 24;
            let mut plain = frame.to_vec();
            let (accepted_tag, rejected_tag) = if state == 5 {
                (0x50, 0x40)
            } else {
                (0x40, 0x50)
            };
            plain.extend_from_slice(&[accepted_tag, 24]);
            let mut encrypted = vec![0; plain.len() + 40];
            encrypted[..plain.len()].copy_from_slice(&plain);
            let mut n = plain.len() as u64;
            let capacity = encrypted.len() as u64;
            assert_eq!(
                sender.transform_send(&mut encrypted, &mut n, capacity),
                Ok(0)
            );
            let mut bad_suffix = plain.clone();
            bad_suffix[24] = rejected_tag;
            let mut encrypted_bad = vec![0; bad_suffix.len() + 40];
            encrypted_bad[..bad_suffix.len()].copy_from_slice(&bad_suffix);
            n = bad_suffix.len() as u64;
            let capacity = encrypted_bad.len() as u64;
            assert_eq!(
                sender.transform_send(&mut encrypted_bad, &mut n, capacity),
                Ok(0)
            );
            let mut fallback = frame.to_vec();
            fallback.extend_from_slice(&[0x60, 24]);
            let cases = [
                (encrypted, 0, Some(0), LocalReceivePath::KnownTransformed),
                (
                    encrypted_bad,
                    4,
                    Some(0),
                    LocalReceivePath::KnownSuffixRejected,
                ),
                (
                    vec![0x01, 0x02],
                    4,
                    Some(4),
                    LocalReceivePath::KnownTransformRejected,
                ),
                (
                    fallback,
                    5,
                    Some(4),
                    LocalReceivePath::KnownOriginalFallback,
                ),
            ];
            for (packet, status, transform_status, path) in cases {
                let mut driver = WindowsInputDriver::new(N160PacketIo {
                    bytes: packet,
                    sends: 0,
                });
                let mut buffers = InputBuffers::new();
                buffers.output.fill(0xee);
                buffers.count = 17;
                let mut crypto = WindowsHandshakeCrypto::with_fake_state_two(&mut backend);
                let mut services = UnavailableProcessedServices;
                let outcome = driver
                    .poll_once(
                        &mut manager,
                        &mut crypto,
                        &mut policy,
                        &mut services,
                        &mut buffers,
                    )
                    .unwrap()
                    .into_parts()
                    .1
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    outcome.input.receive.selected,
                    Some((EstablishedAssociation(101), id))
                );
                assert_eq!(outcome.input.receive.local.status, status);
                assert_eq!(outcome.input.receive.local.path, path);
                assert_eq!(outcome.input.receive.transform_status, transform_status);
                assert_eq!(outcome.handler, None);
                if status == 4 {
                    assert_eq!(
                        outcome.input.continuation,
                        InputContinuation::Stopped { status: 4 }
                    );
                    assert_eq!(outcome.disposition, OutputDisposition::NoData);
                    assert_eq!(buffers.count, 2048);
                    if transform_status == Some(0) {
                        assert_eq!(&buffers.output[..24], &frame);
                        assert_eq!(&buffers.output[24..26], &[rejected_tag, 24]);
                    } else {
                        assert_eq!(&buffers.output[..2], &[0x01, 0x02]);
                    }
                } else {
                    assert_eq!(
                        outcome.input.continuation,
                        InputContinuation::Processed {
                            alternate: status == 5
                        }
                    );
                    assert!(matches!(
                        outcome.disposition,
                        OutputDisposition::Processed {
                            decision: EnvelopeDecision::Discard,
                            ..
                        }
                    ));
                    assert_eq!(buffers.count, 24);
                    assert_eq!(&buffers.output[..24], &frame);
                }
                assert_eq!(
                    (policy.reserves, policy.commits, policy.releases),
                    (0, 0, 0)
                );
                assert_eq!(
                    (
                        manager.owner().len(),
                        manager.owner().pending_len(),
                        driver.io().sends
                    ),
                    (1, 0, 0)
                );
                assert_eq!(manager.owner().record(id).unwrap().reset_words, [7, 8]);
            }
            assert_eq!(backend.calls, 0);
        }
    }
    #[test]
    fn n161_driver_refuses_all_later_policy_input_after_unwind() {
        use super::super::miss_admission::MissPanicPhase;
        let mut manager = n159_manager(HandshakeOwner::new(2, 2).unwrap());
        let mut policy = n159_policy(n159_reserved(11));
        policy.panic_on_reserve = true;
        let mut backend = N159Backend::default();
        let mut buffers = InputBuffers::new();
        let (_, result) = n159_poll(&mut manager, &mut policy, &mut backend, &mut buffers);
        assert!(matches!(
            result.unwrap(),
            Err(ManagerError {
                cause: ManagerCause::Input(InputError::Pending(PendingDispatchError::Miss(
                    MissFailure::Poisoned(MissPanicPhase::Reserve)
                ))),
                ..
            })
        ));
        let mut driver = WindowsInputDriver::new(io(
            Err("must not receive after poison"),
            Ok(RawSendOutcome::WouldBlock),
        ));
        let mut services = UnavailableProcessedServices;
        let mut crypto = WindowsHandshakeCrypto::with_fake_state_two(&mut backend);
        assert!(matches!(
            driver.poll_once(
                &mut manager,
                &mut crypto,
                &mut policy,
                &mut services,
                &mut buffers
            ),
            Err(DriverReceiveError::AdmissionPoisoned(
                MissPanicPhase::Reserve
            ))
        ));
        assert_eq!((driver.io().reads, driver.io().sends), (0, 0));
        assert_eq!(
            (
                policy.reserves,
                policy.commits,
                policy.releases,
                backend.calls,
                manager.owner().len()
            ),
            (1, 0, 0, 0, 0)
        );
    }
    #[test]
    fn n172_legacy_and_policy_entrypoints_preserve_quarantined_owner() {
        use super::super::{HandshakeInputRequest, miss_admission::MissPoison};
        use dayz_transport::handshake_record::HandlerOutput;
        for phase in [
            MissPanicPhase::Reserve,
            MissPanicPhase::Start,
            MissPanicPhase::Commit,
            MissPanicPhase::Release,
        ] {
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            let MissDecision::Reserved(reservation) = n159_reserved(11) else {
                unreachable!()
            };
            owner.miss_poison = Some(MissPoison {
                phase,
                source: source(1),
                outstanding: Some(reservation),
            });
            let request = HandshakeInputRequest {
                source: source(1),
                admission: PendingAdmission::Enabled {
                    pending: PendingSelector(12),
                    metadata: metadata(102),
                },
            };
            let mut backend = N159Backend::default();
            let mut crypto = WindowsHandshakeCrypto::with_fake_state_two(&mut backend);
            let mut policy = n159_policy(n159_reserved(13));
            let mut output = [0xa5; 64];
            let mut count = 789;
            let original_handler = Some(HandlerOutput {
                kind: 99,
                metadata: metadata(701),
            });
            let mut handler = original_handler;
            let poisoned_input =
                || InputError::Pending(PendingDispatchError::Miss(MissFailure::Poisoned(phase)));
            assert!(matches!(
                owner.dispatch_pending(
                    request,
                    &mut crypto,
                    &[0, 0],
                    &mut output,
                    &mut count,
                    &mut handler
                ),
                Err(PendingDispatchError::Miss(MissFailure::Poisoned(p))) if p == phase
            ));
            assert_eq!(
                owner.process_input(
                    request,
                    &mut crypto,
                    &[0, 0],
                    &mut output,
                    &mut count,
                    &mut handler
                ),
                Err(poisoned_input())
            );
            assert_eq!(
                owner.process_input_with_policy(
                    source(1),
                    &mut policy,
                    &mut crypto,
                    &[0, 0],
                    &mut output,
                    &mut count,
                    &mut handler
                ),
                Err(poisoned_input())
            );
            let mut manager = n159_manager(owner);
            let control = manager.control();
            let mut io = io(Err("unpolled"), Ok(RawSendOutcome::WouldBlock));
            let mut services = UnavailableProcessedServices;
            for use_policy in [false, true] {
                let consumers = ManagerConsumers {
                    reply: &mut io,
                    processed: &mut services,
                };
                let result = if use_policy {
                    manager.process_with_policy(
                        source(1),
                        &mut policy,
                        &mut crypto,
                        &[0, 0],
                        &mut output,
                        &mut count,
                        consumers,
                    )
                } else {
                    manager.process(
                        request,
                        &mut crypto,
                        &[0, 0],
                        &mut output,
                        &mut count,
                        consumers,
                    )
                };
                assert!(matches!(
                    result,
                    Err(ManagerError {
                        phase: ManagerPhase::InputAttempt,
                        cause: ManagerCause::Input(error),
                        handler: None,
                        source: peer,
                    }) if error == poisoned_input() && peer == source(1)
                ));
            }
            assert_eq!(output, [0xa5; 64]);
            assert_eq!(count, 789);
            assert_eq!(handler, original_handler);
            assert_eq!(
                (policy.reserves, policy.commits, policy.releases),
                (0, 0, 0)
            );
            assert_eq!((io.reads, io.sends, backend.calls), (0, 0, 0));
            assert_eq!(manager.control(), control);
            assert!(manager.cached_reply().is_none());
            assert_eq!(
                (manager.owner().len(), manager.owner().pending_len()),
                (0, 0)
            );
            let poison = manager.owner().miss_poison().unwrap();
            assert_eq!((poison.phase, poison.source), (phase, source(1)));
            assert_eq!(poison.outstanding.as_ref().unwrap().token, 23);
        }
    }
    #[test]
    fn n170_every_poison_phase_preserves_datagram_buffers_and_reservation() {
        use super::super::miss_admission::MissPoison;
        for phase in [
            MissPanicPhase::Reserve,
            MissPanicPhase::Start,
            MissPanicPhase::Commit,
            MissPanicPhase::Release,
        ] {
            let mut owner = HandshakeOwner::new(2, 2).unwrap();
            let MissDecision::Reserved(reservation) = n159_reserved(11) else {
                unreachable!()
            };
            let token = reservation.token;
            owner.miss_poison = Some(MissPoison {
                phase,
                source: source(1),
                outstanding: Some(reservation),
            });
            let mut manager = n159_manager(owner);
            let mut policy = n159_policy(n159_reserved(12));
            let mut backend = N159Backend::default();
            let mut crypto = WindowsHandshakeCrypto::with_fake_state_two(&mut backend);
            let mut services = UnavailableProcessedServices;
            let mut buffers = InputBuffers::new();
            buffers.input.fill(0xa5);
            buffers.output.fill(0x5a);
            buffers.count = 789;
            let mut driver = WindowsInputDriver::new(io(
                Err("unpolled I/O error"),
                Ok(RawSendOutcome::WouldBlock),
            ));
            assert!(matches!(
                driver.poll_once(
                    &mut manager,
                    &mut crypto,
                    &mut policy,
                    &mut services,
                    &mut buffers
                ),
                Err(DriverReceiveError::AdmissionPoisoned(p)) if p == phase
            ));
            assert_eq!((driver.io().reads, driver.io().sends), (0, 0));
            assert_eq!(
                (policy.reserves, policy.commits, policy.releases),
                (0, 0, 0)
            );
            assert_eq!(backend.calls, 0);
            assert_eq!(buffers.input, [0xa5; 2047]);
            assert_eq!(buffers.output, [0x5a; 2048]);
            assert_eq!(buffers.count, 789);
            let poison = manager.owner().miss_poison().unwrap();
            assert_eq!((poison.phase, poison.source), (phase, source(1)));
            assert_eq!(poison.outstanding.as_ref().unwrap().token, token);
        }
    }
}
