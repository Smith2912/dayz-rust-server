//! Owned new-entry transaction around the scoped state-1 handler.
//!
//! This models bounded Rust custody, not native pool layout or admission.
use super::{HandshakeAdmissionKind, HandshakeOwner};
use crate::SessionId;
use dayz_transport::{
    handshake_record::{
        HandlerOutput, HandshakePeer, HandshakeRecord, PendingSelector, RecordMetadata,
    },
    state_one::{StateOneBackend, StateOneError, process_state_one},
};
use std::net::SocketAddrV4;

/// Explicit source, pending selector and opaque caller metadata for a new entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewStateOne {
    pub source: SocketAddrV4,
    pub pending: PendingSelector,
    pub metadata: RecordMetadata,
}

/// The normalized local status and a retained ID only on successful handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartedStateOne {
    pub status: u32,
    pub session: Option<SessionId>,
}

/// Typed admission or state-1 handler failure, not a native numeric mapping.
#[derive(Debug, PartialEq, Eq)]
pub enum StartStateOneError<E> {
    Admission(HandshakeAdmissionKind),
    Handler(StateOneError<E>),
}

impl<K> HandshakeOwner<K> {
    /// Admit and process one new state-1 record under the existing owner.
    ///
    /// Numeric or typed handler failure removes this newly admitted record and
    /// drops its key, without rolling back caller buffers, count or result.
    /// Existing records remain under the separate existing-entry API.
    pub fn start_state_one<B: StateOneBackend<Key = K>>(
        &mut self,
        request: NewStateOne,
        backend: &mut B,
        input: &[u8],
        output: &mut [u8],
        count: &mut u64,
        result: &mut Option<HandlerOutput>,
    ) -> Result<StartedStateOne, StartStateOneError<B::Error>> {
        let mut metadata = request.metadata;
        metadata.auxiliary = HandshakePeer::from_ipv4(request.source).0;
        let record = HandshakeRecord {
            state: 1,
            key: None,
            metadata,
            reset_words: [0, 0],
        };
        let id = match self.admit(request.source, request.pending, record) {
            Ok(id) => id,
            Err(error) => match error.kind {
                HandshakeAdmissionKind::DuplicateSocket { .. }
                | HandshakeAdmissionKind::DuplicatePeer { .. } => {
                    return Ok(StartedStateOne {
                        status: 6,
                        session: None,
                    });
                }
                HandshakeAdmissionKind::Full => {
                    return Ok(StartedStateOne {
                        status: 2,
                        session: None,
                    });
                }
                kind @ HandshakeAdmissionKind::PendingSelectorInUse => {
                    return Err(StartStateOneError::Admission(kind));
                }
            },
        };
        let handled = {
            // A just-admitted ID must resolve while `self` is exclusively held.
            let entry = self
                .sessions
                .get_mut(id)
                .expect("just-admitted session must exist");
            process_state_one(backend, &mut entry.record, input, output, count, result)
        };
        match handled {
            Ok(status) if status as u32 == 0 => Ok(StartedStateOne {
                status: 0,
                session: Some(id),
            }),
            Ok(status) => {
                drop(
                    self.remove(id)
                        .expect("just-admitted session must remain owned"),
                );
                Ok(StartedStateOne {
                    status: status as u32,
                    session: None,
                })
            }
            Err(error) => {
                drop(
                    self.remove(id)
                        .expect("just-admitted session must remain owned"),
                );
                Err(StartStateOneError::Handler(error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    const META: RecordMetadata = RecordMetadata {
        association: 0x1234_5678,
        route: [3; 8],
        auxiliary: [9; 8],
    };
    const OLD: HandlerOutput = HandlerOutput {
        kind: 99,
        metadata: META,
    };
    const INPUT: &[u8] = &[0xab, 0x10, 1];
    fn source(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new([127, 0, 0, 1].into(), port)
    }
    fn request(port: u16, pending: u16) -> NewStateOne {
        NewStateOne {
            source: source(port),
            pending: PendingSelector(pending),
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
        generate_error: bool,
        encrypt_status: u32,
        calls: Vec<&'static str>,
    }
    impl Fake {
        fn new(drops: Rc<Cell<u32>>) -> Self {
            Self {
                drops,
                import_status: 0,
                generate_error: false,
                encrypt_status: 0,
                calls: Vec::new(),
            }
        }
    }
    impl StateOneBackend for Fake {
        type Key = Key;
        type Public = ();
        type Error = &'static str;
        fn import_public(
            &mut self,
            output: &mut Option<()>,
            payload: &[u8],
        ) -> Result<u64, Self::Error> {
            self.calls.push("import");
            assert_eq!(payload, &[0xab]);
            *output = Some(());
            Ok(self.import_status)
        }
        fn generate(&mut self, output: &mut Option<Key>) -> Result<u32, Self::Error> {
            self.calls.push("generate");
            *output = Some(Key(self.drops.clone()));
            if self.generate_error {
                Err("generate")
            } else {
                Ok(0)
            }
        }
        fn serialize(
            &mut self,
            _: &Key,
            output: &mut [u8],
            count: &mut u64,
        ) -> Result<u32, Self::Error> {
            self.calls.push("serialize");
            assert_eq!(output.len(), 512);
            output[..3].copy_from_slice(&[5, 6, 7]);
            *count = 3;
            Ok(0)
        }
        fn encrypt(
            &mut self,
            _: &(),
            output: &mut [u8],
            count: &mut u64,
            _: u64,
        ) -> Result<u32, Self::Error> {
            self.calls.push("encrypt");
            output[0] = 0x91;
            *count = 4;
            Ok(self.encrypt_status)
        }
        fn release_public(&mut self, _: ()) {
            self.calls.push("release_public");
        }
        fn release_peer(&mut self, key: Key) {
            self.calls.push("release_peer");
            drop(key);
        }
    }

    #[test]
    fn empty_success_keeps_entry_and_copies_source_padding() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops);
        let mut owner = HandshakeOwner::new(2, 2).unwrap();
        let mut output = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        let started = owner
            .start_state_one(
                request(0x1234, 77),
                &mut backend,
                &[],
                &mut output,
                &mut count,
                &mut result,
            )
            .unwrap();
        let id = started.session.unwrap();
        assert_eq!(started.status, 0);
        assert!(backend.calls.is_empty());
        assert_eq!(count, 2);
        assert_eq!(&output[..2], &[0, 0]);
        let entry = owner.record(id).unwrap();
        assert_eq!(entry.state, 1);
        assert!(entry.key.is_none());
        assert_eq!(entry.reset_words, [0, 0]);
        assert_eq!(entry.metadata.association, META.association);
        assert_eq!(entry.metadata.route, META.route);
        assert_eq!(entry.metadata.auxiliary, [127, 0, 0, 1, 0x34, 0x12, 0, 0]);
        assert_eq!(result.unwrap().metadata, entry.metadata);
        assert_eq!(
            owner.pending_for_source(source(0x1234)),
            Some((PendingSelector(77), id))
        );
    }

    #[test]
    fn duplicate_full_and_selector_collision_preserve_existing_and_caller() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops);
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 4];
        let mut count = 4;
        let mut result = None;
        let id = owner
            .start_state_one(
                request(1, 7),
                &mut backend,
                &[],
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
            owner.start_state_one(
                request(1, 8),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 6,
                session: None
            })
        );
        assert_eq!(
            owner.start_state_one(
                request(2, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StartStateOneError::Admission(
                HandshakeAdmissionKind::PendingSelectorInUse
            ))
        );
        assert_eq!(
            owner.start_state_one(
                request(2, 8),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 2,
                session: None
            })
        );
        assert!(backend.calls.is_empty());
        assert_eq!(out, [0xee; 4]);
        assert_eq!(count, 4);
        assert_eq!(result, Some(OLD));
        assert_eq!(owner.len(), 1);
        assert!(owner.record(id).is_some());
    }

    #[test]
    fn short_capacity_and_numeric_failure_remove_new_entry_and_normalize() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops);
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 4];
        let mut count = 1;
        let mut result = Some(OLD);
        assert_eq!(
            owner.start_state_one(
                request(1, 7),
                &mut backend,
                &[],
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 3,
                session: None
            })
        );
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_len(), 0);
        assert_eq!(out, [0xee; 4]);
        assert_eq!(count, 1);
        assert_eq!(result, Some(OLD));
        count = 4;
        backend.import_status = 0xface_0000_0000_0007;
        assert_eq!(
            owner.start_state_one(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 7,
                session: None
            })
        );
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_for_source(source(1)), None);
    }

    #[test]
    fn new_typed_failure_drops_partial_key_and_invalidates_id() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        backend.generate_error = true;
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        let old_id = owner
            .start_state_one(
                request(1, 7),
                &mut backend,
                &[],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        drop(owner.remove(old_id));
        count = 6;
        result = Some(OLD);
        assert_eq!(
            owner.start_state_one(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Err(StartStateOneError::Handler(StateOneError::Backend(
                "generate"
            )))
        );
        assert_eq!(drops.get(), 1);
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_len(), 0);
        assert_eq!(owner.pending_for_source(source(1)), None);
        assert_eq!(result, Some(OLD));
        // A later occupation must not resurrect an earlier ID.
        backend.generate_error = false;
        count = 6;
        let id = owner
            .start_state_one(
                request(1, 7),
                &mut backend,
                &[],
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap()
            .session
            .unwrap();
        assert_ne!(id, old_id);
        assert!(owner.record(old_id).is_none());
        assert!(owner.record(id).is_some());
    }

    #[test]
    fn nonzero_upper_bits_with_zero_eax_keep_the_successful_entry() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        backend.import_status = 0x1234_0000_0000_0000;
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = None;
        let started = owner
            .start_state_one(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result,
            )
            .unwrap();
        assert_eq!(started.status, 0);
        let id = started.session.unwrap();
        assert_eq!(owner.record(id).unwrap().state, 3);
        assert_eq!(count, 4);
        assert_eq!(out[0], 0x91);
        assert_eq!(result.unwrap().kind, 1);
        assert_eq!(drops.get(), 0);
        drop(owner.remove(id));
        assert_eq!(drops.get(), 1);
    }

    #[test]
    fn post_copy_failure_keeps_bytes_but_drops_new_key() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let mut out = [0xee; 6];
        let mut count = 4;
        let mut result = Some(OLD);
        assert_eq!(
            owner.start_state_one(
                request(1, 7),
                &mut backend,
                INPUT,
                &mut out,
                &mut count,
                &mut result
            ),
            Ok(StartedStateOne {
                status: 3,
                session: None
            })
        );
        assert_eq!(&out[..4], &[5, 6, 7, 0xee]);
        assert_eq!(count, 4);
        assert_eq!(result, Some(OLD));
        assert_eq!(drops.get(), 1);
        assert_eq!(owner.len(), 0);
        assert_eq!(owner.pending_len(), 0);
    }

    #[test]
    fn existing_entry_failure_retains_record_and_key() {
        let drops = Rc::new(Cell::new(0));
        let mut backend = Fake::new(drops.clone());
        backend.generate_error = true;
        let mut owner = HandshakeOwner::new(1, 1).unwrap();
        let rec = HandshakeRecord {
            state: 1,
            key: None,
            metadata: META,
            reset_words: [0, 0],
        };
        let id = owner.admit(source(1), PendingSelector(7), rec).unwrap();
        let mut out = [0xee; 6];
        let mut count = 6;
        let mut result = Some(OLD);
        assert!(
            owner
                .process_state_one(id, &mut backend, INPUT, &mut out, &mut count, &mut result)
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
