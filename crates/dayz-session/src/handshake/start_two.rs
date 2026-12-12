//! Owned new-entry transaction around the scoped state-2 handler.
//!
//! This models bounded Rust custody, not native pool layout or admission.
use super::{HandshakeAdmissionKind, HandshakeOwner};
use crate::SessionId;
use dayz_transport::{
    handshake_record::{
        HandlerOutput, HandshakePeer, HandshakeRecord, PendingSelector, RecordMetadata,
    },
    state_two::{StateTwoBackend, StateTwoError, process_state_two},
};
use std::net::SocketAddrV4;

/// Explicit source, pending selector and opaque caller metadata for a new entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewStateTwo {
    pub source: SocketAddrV4,
    pub pending: PendingSelector,
    pub metadata: RecordMetadata,
}

/// The normalized local status and a retained ID only on successful handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartedStateTwo {
    pub status: u32,
    pub session: Option<SessionId>,
}

/// Typed admission or state-2 handler failure, not a native numeric mapping.
#[derive(Debug, PartialEq, Eq)]
pub enum StartStateTwoError<E> {
    Admission(HandshakeAdmissionKind),
    Handler(StateTwoError<E>),
}

impl<K> HandshakeOwner<K> {
    /// Admit and process one new state-2 record under the existing owner.
    ///
    /// Numeric or typed handler failure removes this newly admitted record and
    /// drops its key, without rolling back caller buffers, count or result.
    /// Existing records remain under the separate existing-entry API.
    pub fn start_state_two<B: StateTwoBackend<Key = K>>(
        &mut self,
        request: NewStateTwo,
        backend: &mut B,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<StartedStateTwo, StartStateTwoError<B::Error>> {
        let mut metadata = request.metadata;
        metadata.auxiliary = HandshakePeer::from_ipv4(request.source).0;
        let record = HandshakeRecord {
            state: 2,
            key: None,
            metadata,
            reset_words: [0, 0],
        };
        let id = match self.admit(request.source, request.pending, record) {
            Ok(id) => id,
            Err(error) => match error.kind {
                HandshakeAdmissionKind::DuplicateSocket { .. }
                | HandshakeAdmissionKind::DuplicatePeer { .. } => {
                    return Ok(StartedStateTwo {
                        status: 6,
                        session: None,
                    });
                }
                HandshakeAdmissionKind::Full => {
                    return Ok(StartedStateTwo {
                        status: 2,
                        session: None,
                    });
                }
                kind @ HandshakeAdmissionKind::PendingSelectorInUse => {
                    return Err(StartStateTwoError::Admission(kind));
                }
            },
        };
        let handled = {
            // A just-admitted ID must resolve while `self` is exclusively held.
            let entry = self
                .sessions
                .get_mut(id)
                .expect("just-admitted session must exist");
            process_state_two(backend, &mut entry.record, input, output, count, result)
        };
        match handled {
            Ok(status) if status as u32 == 0 => Ok(StartedStateTwo {
                status: 0,
                session: Some(id),
            }),
            Ok(status) => {
                drop(
                    self.remove(id)
                        .expect("just-admitted session must remain owned"),
                );
                Ok(StartedStateTwo {
                    status: status as u32,
                    session: None,
                })
            }
            Err(error) => {
                drop(
                    self.remove(id)
                        .expect("just-admitted session must remain owned"),
                );
                Err(StartStateTwoError::Handler(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    const META: RecordMetadata = RecordMetadata {
        association: 9,
        route: [1; 8],
        auxiliary: [2; 8],
    };
    const OLD: HandlerOutput = HandlerOutput {
        kind: 99,
        metadata: META,
    };
    const INPUT: &[u8] = &[0xab, 0x20, 1];
    fn source(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), port)
    }
    fn request(port: u16, selector: u16) -> NewStateTwo {
        NewStateTwo {
            source: source(port),
            pending: PendingSelector(selector),
            metadata: META,
        }
    }
    #[derive(Debug)]
    struct Key(Rc<Cell<u32>>);
    impl Drop for Key {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    struct Fake {
        drops: Rc<Cell<u32>>,
        import_status: u64,
        import_error: bool,
        reply_status: u64,
    }
    impl Fake {
        fn new(drops: Rc<Cell<u32>>) -> Self {
            Self {
                drops,
                import_status: 0,
                import_error: false,
                reply_status: 0,
            }
        }
    }
    impl StateTwoBackend for Fake {
        type Key = Key;
        type Error = &'static str;
        fn public_reply(&mut self, out: &mut [u8], count: &mut u64) -> Result<u64, Self::Error> {
            out[0] = 42;
            *count = 1;
            Ok(0)
        }
        fn decode(&mut self, _: &mut [u8], _: &mut u64, _: u64) -> Result<u64, Self::Error> {
            Ok(0)
        }
        fn import(&mut self, out: &mut Option<Key>, payload: &[u8]) -> Result<u64, Self::Error> {
            assert_eq!(payload, &[0xab]);
            *out = Some(Key(self.drops.clone()));
            if self.import_error {
                Err("import")
            } else {
                Ok(self.import_status)
            }
        }
        fn reply(
            &mut self,
            _: &mut Key,
            out: &mut [u8],
            count: &mut u64,
        ) -> Result<u64, Self::Error> {
            out[0] = 0x91;
            *count = 1;
            Ok(self.reply_status)
        }
    }
    #[test]
    fn success_retains_owner_metadata_and_key() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        let id = owner
            .start_state_two(
                request(0x1234, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        let rec = owner.record(id).unwrap();
        assert_eq!(rec.state, 4);
        assert!(rec.key.is_some());
        assert_eq!(rec.reset_words, [0, 0]);
        assert_eq!(rec.metadata.association, META.association);
        assert_eq!(rec.metadata.route, META.route);
        assert_eq!(rec.metadata.auxiliary, [127, 0, 0, 1, 0x34, 0x12, 0, 0]);
        assert_eq!(result.unwrap().metadata, rec.metadata);
        assert_eq!(out[0], 0x91);
        assert_eq!(count, 1);
        assert_eq!(
            owner.pending_for_source(source(0x1234)),
            Some((PendingSelector(7), id))
        );
        drop(owner.remove(id));
        assert_eq!(drops.get(), 1);
    }
    #[test]
    fn admission_rejections_preserve_existing_and_caller_effects() {
        let mut backend = Fake::new(Rc::new(Cell::new(0)));
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        let id = owner
            .start_state_two(
                request(1, 7),
                &mut backend,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        out.fill(0xee);
        count = 4;
        result = Some(OLD);
        assert_eq!(
            owner.start_state_two(
                request(1, 8),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateTwo {
                status: 6,
                session: None
            })
        );
        assert_eq!(
            owner.start_state_two(
                request(2, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StartStateTwoError::Admission(
                HandshakeAdmissionKind::PendingSelectorInUse
            ))
        );
        assert_eq!(
            owner.start_state_two(
                request(2, 8),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateTwo {
                status: 2,
                session: None
            })
        );
        assert_eq!(out, [0xee; 4]);
        assert_eq!(count, 4);
        assert_eq!(result, Some(OLD));
        assert!(owner.record(id).is_some());
    }
    #[test]
    fn new_failures_drop_partial_key_preserve_effects_and_invalidate_generations() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        let old = owner
            .start_state_two(
                request(1, 7),
                &mut backend,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        drop(owner.remove(old));
        count = 4;
        result = Some(OLD);
        backend.reply_status = 0x1234_0000_0000_0007;
        assert_eq!(
            owner.start_state_two(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateTwo {
                status: 7,
                session: None
            })
        );
        assert_eq!(out[0], 0x91);
        assert_eq!(count, 1);
        assert_eq!(result, Some(OLD));
        assert_eq!(drops.get(), 1);
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_len(), 0);
        assert_eq!(owner.pending_for_source(source(1)), None);
        backend.import_error = true;
        count = 4;
        assert_eq!(
            owner.start_state_two(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StartStateTwoError::Handler(StateTwoError::Backend(
                "import"
            )))
        );
        assert_eq!(drops.get(), 2);
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_len(), 0);
        backend.import_error = false;
        count = 4;
        let new_id = owner
            .start_state_two(
                request(1, 7),
                &mut backend,
                &[0, 0],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        assert_ne!(old, new_id);
        assert!(owner.record(old).is_none());
        assert!(owner.record(new_id).is_some());
    }
    #[test]
    fn existing_failure_retains_partial_key_and_entry() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        backend.import_error = true;
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let id = owner
            .admit(
                source(1),
                PendingSelector(7),
                HandshakeRecord {
                    state: 2,
                    key: None,
                    metadata: META,
                    reset_words: [0, 0],
                },
            )
            .unwrap();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = Some(OLD);
        assert!(
            owner
                .process_state_two(id, &mut backend, INPUT, &mut out, &mut count, &mut result)
                .is_err()
        );
        assert_eq!(drops.get(), 0);
        assert!(owner.record(id).unwrap().key.is_some());
        assert_eq!(
            owner.pending_for_source(source(1)),
            Some((PendingSelector(7), id))
        );
        drop(owner.remove(id));
        assert_eq!(drops.get(), 1);
    }
}
