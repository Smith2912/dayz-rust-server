//! Actual pending dispatch composed with established receive under one owner.
use super::miss_admission::{MissAdmissionPolicy, MissFailure};
use super::*;
use dayz_transport::{
    peer_keys_windows::{OwnedPeerKey, PeerKeyProvider},
    peer_material::PeerMaterialFactory,
    receive_transform::ReceiveTransformError,
    rsa_public_windows::{OwnedRsaKeyPair, RsaBindingProvider},
    state_one::StateOneError,
    state_one_windows::{StateOneCryptoError, WindowsStateOneBackend},
    state_session::StateSessionError,
    state_two::{StateTwoBackend, StateTwoError},
    state_two_windows::{StateTwoCryptoError, WindowsStateTwoBackend},
};

/// Required live owners, borrowed for this operation. Generation and import
/// budgets are explicit caller choices; this creates no per-packet RSA key.
/// A generated shared RSA record consumes a slot in its original provider, so
/// callers must separately budget temporary imports or use a separate provider.
pub struct WindowsHandshakeCrypto<'a> {
    rsa: Option<&'a OwnedRsaKeyPair>,
    public: Option<&'a RsaBindingProvider>,
    peers: Option<&'a mut PeerKeyProvider>,
    #[cfg(test)]
    fake: Option<&'a mut dyn StateTwoBackend<Key = OwnedPeerKey, Error = StateTwoCryptoError>>,
}

impl<'a> WindowsHandshakeCrypto<'a> {
    pub fn new(
        rsa: &'a OwnedRsaKeyPair,
        public: &'a RsaBindingProvider,
        peers: &'a mut PeerKeyProvider,
    ) -> Self {
        Self {
            rsa: Some(rsa),
            public: Some(public),
            peers: Some(peers),
            #[cfg(test)]
            fake: None,
        }
    }
    pub(super) fn new_join_challenge(&mut self) -> Option<std::num::NonZeroU32> {
        let mut bytes = [0; 4];
        let provider = self.peers.as_deref_mut()?;
        if provider.random(&mut bytes) < 0 {
            return None;
        }
        std::num::NonZeroU32::new(u32::from_le_bytes(bytes))
    }
    #[cfg(test)]
    pub(super) fn with_fake_state_two(
        fake: &'a mut dyn StateTwoBackend<Key = OwnedPeerKey, Error = StateTwoCryptoError>,
    ) -> Self {
        Self {
            rsa: None,
            public: None,
            peers: None,
            fake: Some(fake),
        }
    }
    fn state_two(&mut self) -> StateTwoAdapter<'_> {
        #[cfg(test)]
        if let Some(fake) = self.fake.as_deref_mut() {
            return StateTwoAdapter::Fake(fake);
        }
        StateTwoAdapter::Native(WindowsStateTwoBackend::new(
            self.rsa.expect("native rsa"),
            self.peers.as_deref_mut().expect("native peers"),
        ))
    }
}

enum StateTwoAdapter<'a> {
    Native(WindowsStateTwoBackend<'a>),
    #[cfg(test)]
    Fake(&'a mut dyn StateTwoBackend<Key = OwnedPeerKey, Error = StateTwoCryptoError>),
}
impl StateTwoBackend for StateTwoAdapter<'_> {
    type Key = OwnedPeerKey;
    type Error = StateTwoCryptoError;
    fn public_reply(&mut self, o: &mut [u8], c: &mut u64) -> Result<u64, Self::Error> {
        match self {
            Self::Native(b) => b.public_reply(o, c),
            #[cfg(test)]
            Self::Fake(b) => b.public_reply(o, c),
        }
    }
    fn decode(&mut self, b: &mut [u8], c: &mut u64, n: u64) -> Result<u64, Self::Error> {
        match self {
            Self::Native(x) => x.decode(b, c, n),
            #[cfg(test)]
            Self::Fake(x) => x.decode(b, c, n),
        }
    }
    fn import(&mut self, o: &mut Option<Self::Key>, p: &[u8]) -> Result<u64, Self::Error> {
        match self {
            Self::Native(b) => b.import(o, p),
            #[cfg(test)]
            Self::Fake(b) => b.import(o, p),
        }
    }
    fn reply(&mut self, k: &mut Self::Key, o: &mut [u8], c: &mut u64) -> Result<u64, Self::Error> {
        match self {
            Self::Native(b) => b.reply(k, o, c),
            #[cfg(test)]
            Self::Fake(b) => b.reply(k, o, c),
        }
    }
}

/// New-entry metadata and labels are explicit Rust manager policy inputs.
/// They are not a recovered native UID allocation or metadata-origin claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingAdmission {
    Disabled,
    Enabled {
        pending: PendingSelector,
        metadata: dayz_transport::handshake_record::RecordMetadata,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandshakeInputRequest {
    pub source: SocketAddrV4,
    pub admission: PendingAdmission,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingDispatchOutcome {
    pub status: u64,
    pub session: Option<SessionId>,
    /// True only when this operation retained a newly admitted entry.
    pub created: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PendingDispatchError {
    BindingUnavailable,
    Miss(MissFailure<StateTwoCryptoError>),
    StateOne(OwnerStateError<StateOneError<StateOneCryptoError>>),
    StateTwo(OwnerStateError<StateTwoError<StateTwoCryptoError>>),
    Migration(OwnerStateError<StateSessionError<MigrationCryptoError>>),
    NewStateTwo(StartStateTwoError<StateTwoCryptoError>),
}

/// Local routing only. Processed still requires envelope/control/services;
/// Pending still requires kind-specific cache/submission/association consumers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputContinuation {
    Processed { alternate: bool },
    Pending(PendingDispatchOutcome),
    Stopped { status: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputOutcome {
    pub receive: OwnedReceiveOutcome,
    pub continuation: InputContinuation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    Receive(OwnerReceiveError<ReceiveTransformError>),
    Pending(PendingDispatchError),
}

impl HandshakeOwner<OwnedPeerKey> {
    /// Dispatch one original input through the actual pending map and handlers.
    ///
    /// A broken row is unavailable, not a miss. Existing entries retain custody
    /// on handler errors; only the new-entry transaction rolls back its entry.
    /// Caller output/count/result and backend partial effects are not restored.
    pub fn dispatch_pending(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<PendingDispatchOutcome, PendingDispatchError> {
        self.dispatch_pending_inner(request, crypto, input, output, count, result, None)
    }

    fn dispatch_pending_inner(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
        policy: Option<&mut dyn MissAdmissionPolicy>,
    ) -> Result<PendingDispatchOutcome, PendingDispatchError> {
        if let Some(poison) = self.miss_poison() {
            return Err(PendingDispatchError::Miss(MissFailure::Poisoned(
                poison.phase,
            )));
        }
        let peer = HandshakePeer::from_ipv4(request.source);
        let row = self
            .bindings
            .pending
            .iter()
            .find(|row| row.peer.same_identity(peer))
            .copied();
        if let Some(row) = row {
            if self.sessions.peer(row.id) != Some(SocketAddr::V4(request.source)) {
                return Err(PendingDispatchError::BindingUnavailable);
            }
            let entry = self
                .sessions
                .get(row.id)
                .ok_or(PendingDispatchError::BindingUnavailable)?;
            if !entry.peer.same_identity(row.peer) || entry.pending != row.selector {
                return Err(PendingDispatchError::BindingUnavailable);
            }
            let status = match entry.record.state {
                1 => {
                    let mut backend = WindowsStateOneBackend::new(
                        crypto.public.expect("native public"),
                        crypto.peers.as_deref_mut().expect("native peers"),
                    );
                    self.process_state_one(row.id, &mut backend, input, output, count, result)
                        .map_err(PendingDispatchError::StateOne)?
                }
                2 => {
                    let mut backend = crypto.state_two();
                    self.process_state_two(row.id, &mut backend, input, output, count, result)
                        .map_err(PendingDispatchError::StateTwo)?
                }
                3 => self
                    .process_state_three(row.id, input, output, count, result)
                    .map_err(PendingDispatchError::Migration)?,
                4 => self
                    .process_state_four(
                        row.id,
                        crypto.rsa.expect("native rsa"),
                        input,
                        output,
                        count,
                        result,
                    )
                    .map_err(PendingDispatchError::Migration)?,
                // R32's retained handlers accept only1/3 and2/4 respectively.
                // Pending state5/6 routing therefore supplies no game decoder.
                _ => 6,
            };
            return Ok(PendingDispatchOutcome {
                status,
                session: Some(row.id),
                created: false,
            });
        }
        if let Some(policy) = policy {
            // A registry row without its matching pending binding is corrupt,
            // not a new peer. Never reserve over an existing owner.
            if self
                .sessions
                .session_for_peer(SocketAddr::V4(request.source))
                .is_some()
            {
                return Err(PendingDispatchError::BindingUnavailable);
            }
            let mut backend = crypto.state_two();
            let started = self
                .start_at_miss(
                    policy,
                    request.source,
                    &mut backend,
                    input,
                    output,
                    count,
                    result,
                )
                .map_err(PendingDispatchError::Miss)?;
            return Ok(PendingDispatchOutcome {
                status: u64::from(started.status),
                session: started.session,
                created: started.session.is_some(),
            });
        }
        match request.admission {
            PendingAdmission::Disabled => Ok(PendingDispatchOutcome {
                status: 1,
                session: None,
                created: false,
            }),
            PendingAdmission::Enabled { pending, metadata } => {
                let mut backend = crypto.state_two();
                let started = self
                    .start_state_two(
                        NewStateTwo {
                            source: request.source,
                            pending,
                            metadata,
                        },
                        &mut backend,
                        input,
                        output,
                        count,
                        result,
                    )
                    .map_err(PendingDispatchError::NewStateTwo)?;
                Ok(PendingDispatchOutcome {
                    status: u64::from(started.status),
                    session: started.session,
                    created: started.session.is_some(),
                })
            }
        }
    }

    /// Established receive first; only local status1 enters pending dispatch.
    /// Source/input must describe the same fresh positive IPv4 receive. Original
    /// input survives crypto writes to output. This operation has no I/O, service
    /// acceptance or complete native-wrapper side-effect implementation.
    pub fn process_input(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<InputOutcome, InputError> {
        self.process_input_inner(request, crypto, input, output, count, result, None)
    }

    pub fn process_input_with_policy(
        &mut self,
        source: SocketAddrV4,
        policy: &mut dyn MissAdmissionPolicy,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<InputOutcome, InputError> {
        self.process_input_inner(
            HandshakeInputRequest {
                source,
                admission: PendingAdmission::Disabled,
            },
            crypto,
            input,
            output,
            count,
            result,
            Some(policy),
        )
    }

    fn process_input_inner(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
        policy: Option<&mut dyn MissAdmissionPolicy>,
    ) -> Result<InputOutcome, InputError> {
        // Quarantine applies to both legacy explicit and late-policy callers.
        // No receive/crypto/output mutation may bypass the poisoned owner.
        if let Some(poison) = self.miss_poison() {
            return Err(InputError::Pending(PendingDispatchError::Miss(
                MissFailure::Poisoned(poison.phase),
            )));
        }
        let receive = self
            .receive_local(request.source, input, output, count)
            .map_err(InputError::Receive)?;
        self.continue_after_receive(
            request, crypto, input, output, count, result, policy, receive,
        )
    }

    fn continue_after_receive(
        &mut self,
        request: HandshakeInputRequest,
        crypto: &mut WindowsHandshakeCrypto<'_>,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
        policy: Option<&mut dyn MissAdmissionPolicy>,
        receive: OwnedReceiveOutcome,
    ) -> Result<InputOutcome, InputError> {
        if policy.is_some()
            && receive.selected.is_some()
            && receive.local.status == 1
            && self.pending_for_source(request.source).is_none()
        {
            return Err(InputError::Pending(
                PendingDispatchError::BindingUnavailable,
            ));
        }
        // A selected established peer is never a new-entry reservation, even
        // when its local transform returns status 1. Explicit legacy input is
        // unchanged; the driver supplies Disabled for this late-policy path.
        let policy = if receive.selected.is_some() {
            None
        } else {
            policy
        };
        let continuation = match receive.local.status {
            0 => InputContinuation::Processed { alternate: false },
            5 => InputContinuation::Processed { alternate: true },
            1 => InputContinuation::Pending(
                self.dispatch_pending_inner(request, crypto, input, output, count, result, policy)
                    .map_err(InputError::Pending)?,
            ),
            status => InputContinuation::Stopped { status },
        };
        Ok(InputOutcome {
            receive,
            continuation,
        })
    }
}

#[cfg(test)]
pub(in crate::handshake) mod tests;
