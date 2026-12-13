//! Session lifecycle for an operator-supplied, licensed server adapter.
//! The provider owns the vendor protocol, signatures and heartbeat decisions.
//! This module never treats receipt of a client packet as proof of health.
use crate::{SessionId, handshake::admission_gate::PendingAuthRequest};
use std::{collections::HashMap, io, net::SocketAddrV4};

#[cfg(any(windows, target_os = "linux"))]
mod windows;
#[cfg(any(windows, target_os = "linux"))]
pub use windows::Adapter;

const TIMEOUT_MS: u64 = 30_000;
const EVENT_BUDGET: usize = 256;
pub const FRAME_LIMIT: usize = 4096;

pub enum Event {
    Verified(u64),
    Kick(u64),
    Send(u64, Vec<u8>),
}

pub trait Provider {
    fn tick(&mut self) -> io::Result<()>;
    fn add(&mut self, id: u64, steam_id: u64, peer: SocketAddrV4, name: &str) -> bool;
    fn remove(&mut self, id: u64);
    fn receive(&mut self, id: u64, frame: &[u8]) -> bool;
    fn poll(&mut self) -> io::Result<Option<Event>>;
}

struct Player {
    request: PendingAuthRequest,
    deadline_ms: u64,
    verified: bool,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Ready(SessionId),
    Disconnect(SessionId, &'static str),
    Send(SessionId, Vec<u8>),
}

pub struct Protection {
    provider: Box<dyn Provider>,
    players: HashMap<SessionId, Player>,
    by_id: HashMap<u64, SessionId>,
    client_eid: u32,
}

impl Protection {
    pub fn start(mut provider: impl Provider + 'static, client_eid: u32) -> io::Result<Self> {
        // The adapter must use an opaque RawGame ID. It cannot take over
        // messages already decoded by decode_single_client_stage4_ref.
        if matches!(
            client_eid,
            0 | 3 | 5 | 9 | 10 | 12 | 21 | 26..=30 | 32 | 37..=39 | 49 | 53 | 54 | 57 | 58 | 61
            | 70 | 74..=79 | 87 | 88 | 100 | 101 | 110 | 111 | 113 | 122 | 131 | 132 | 135 | 139
            | 144..=149
        ) {
            return Err(io::Error::other("invalid BattlEye message ID"));
        }
        provider.tick()?;
        Ok(Self {
            provider: Box::new(provider),
            players: HashMap::new(),
            by_id: HashMap::new(),
            client_eid,
        })
    }

    pub fn register(
        &mut self,
        request: PendingAuthRequest,
        peer: SocketAddrV4,
        name: &str,
        now_ms: u64,
    ) -> bool {
        if let Some(old) = self.players.get(&request.session) {
            return old.request == request;
        }
        let id = request.request_id.get();
        if self.by_id.contains_key(&id)
            || !self.provider.add(id, request.expected_steam_id, peer, name)
        {
            return false;
        }
        self.by_id.insert(id, request.session);
        self.players.insert(
            request.session,
            Player {
                request,
                deadline_ms: now_ms.saturating_add(TIMEOUT_MS),
                verified: false,
            },
        );
        true
    }

    pub fn remove(&mut self, session: SessionId) {
        if let Some(player) = self.players.remove(&session) {
            let id = player.request.request_id.get();
            self.by_id.remove(&id);
            self.provider.remove(id);
        }
    }

    pub fn verified(&self, session: SessionId, now_ms: u64) -> bool {
        self.players
            .get(&session)
            .is_some_and(|p| p.verified && now_ms < p.deadline_ms)
    }

    pub fn client_eid(&self) -> u32 {
        self.client_eid
    }

    pub fn receive(&mut self, session: SessionId, frame: &[u8]) -> bool {
        let Some(p) = self.players.get(&session) else {
            return false;
        };
        (1..=FRAME_LIMIT).contains(&frame.len())
            && self.provider.receive(p.request.request_id.get(), frame)
    }

    /// Check service health before accepting any proof. Apply removals before
    /// sending actions so queued events cannot revive an expired generation.
    pub fn pump(
        &mut self,
        now_ms: u64,
        mut admitted: impl FnMut(SessionId) -> bool,
    ) -> io::Result<Vec<Action>> {
        self.provider.tick()?;
        let mut actions = Vec::new();
        for (&session, player) in &self.players {
            if !admitted(session) || now_ms >= player.deadline_ms {
                actions.push(Action::Disconnect(session, "expired"));
            }
        }
        for action in &actions {
            if let Action::Disconnect(session, _) = action {
                self.remove(*session);
            }
        }
        for _ in 0..EVENT_BUDGET {
            let Some(event) = self.provider.poll()? else {
                break;
            };
            let id = match event {
                Event::Verified(id) | Event::Kick(id) | Event::Send(id, _) => id,
            };
            let Some(&session) = self.by_id.get(&id) else {
                continue;
            };
            match event {
                Event::Verified(_) => {
                    let p = self.players.get_mut(&session).expect("registered player");
                    if !p.verified {
                        p.verified = true;
                        actions.push(Action::Ready(session));
                    }
                    p.deadline_ms = now_ms.saturating_add(TIMEOUT_MS);
                }
                Event::Kick(_) => {
                    self.remove(session);
                    actions.push(Action::Disconnect(session, "provider_kick"));
                }
                Event::Send(_, frame) if (1..=FRAME_LIMIT).contains(&frame.len()) => {
                    actions.push(Action::Send(session, frame));
                }
                Event::Send(..) => return Err(io::Error::other("invalid BattlEye frame size")),
            }
        }
        actions.retain(|a| match a {
            Action::Ready(s) | Action::Send(s, _) => self.players.contains_key(s),
            Action::Disconnect(..) => true,
        });
        Ok(actions)
    }
}

impl Drop for Protection {
    fn drop(&mut self) {
        for id in self.by_id.keys() {
            self.provider.remove(*id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionRegistry, handshake::admission_gate::AdmissionGate};
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    #[derive(Default)]
    struct Fake {
        failed: bool,
        events: VecDeque<Event>,
        removed: Vec<u64>,
    }
    impl Provider for Rc<RefCell<Fake>> {
        fn tick(&mut self) -> io::Result<()> {
            if self.borrow().failed {
                Err(io::Error::other("offline"))
            } else {
                Ok(())
            }
        }
        fn add(&mut self, _: u64, _: u64, _: SocketAddrV4, _: &str) -> bool {
            !self.borrow().failed
        }
        fn remove(&mut self, id: u64) {
            self.borrow_mut().removed.push(id);
        }
        fn receive(&mut self, _: u64, frame: &[u8]) -> bool {
            frame == [42, 1]
        }
        fn poll(&mut self) -> io::Result<Option<Event>> {
            Ok(self.borrow_mut().events.pop_front())
        }
    }

    #[test]
    fn only_fresh_provider_proof_allows_spawn_and_kicks_win() {
        let mut reg = SessionRegistry::new(1).unwrap();
        let mut gate = AdmissionGate::new(2, 2);
        let peer = SocketAddrV4::new([127, 0, 0, 1].into(), 1111);
        let fake = Rc::new(RefCell::new(Fake::default()));
        let mut be = Protection::start(fake.clone(), 42).unwrap();
        let s = reg.admit(peer.into(), ()).unwrap();
        let req = gate.open_request(s, 1, 11).unwrap();
        let id = req.request_id.get();
        assert!(!be.receive(s, &[42, 1]));
        assert!(be.register(req, peer, "Player", 0));
        assert!(be.receive(s, &[42, 1]));
        assert!(!be.verified(s, 1));
        fake.borrow_mut()
            .events
            .extend([Event::Send(id, vec![42]), Event::Verified(id)]);
        assert_eq!(
            be.pump(10, |_| true).unwrap(),
            [Action::Send(s, vec![42]), Action::Ready(s)]
        );
        assert!(be.verified(s, 11));
        fake.borrow_mut().events.push_back(Event::Verified(id));
        assert!(be.pump(20_000, |_| true).unwrap().is_empty());
        assert!(be.verified(s, 40_000));
        fake.borrow_mut().events.push_back(Event::Verified(id));
        assert_eq!(
            be.pump(50_000, |_| true).unwrap(),
            [Action::Disconnect(s, "expired")]
        );
        assert_eq!(fake.borrow().removed, [id]);
        reg.remove(s);
        let s2 = reg.admit(peer.into(), ()).unwrap();
        let req2 = gate.open_request(s2, 2, 22).unwrap();
        let id2 = req2.request_id.get();
        assert!(be.register(req2, peer, "Player", 50_001));
        fake.borrow_mut()
            .events
            .extend([Event::Verified(id), Event::Kick(id)]);
        assert!(be.pump(50_002, |_| true).unwrap().is_empty());
        assert!(!be.verified(s2, 50_002));
        fake.borrow_mut().events.extend([
            Event::Verified(id2),
            Event::Kick(id2),
            Event::Verified(id2),
        ]);
        assert_eq!(
            be.pump(50_003, |_| true).unwrap(),
            [Action::Disconnect(s2, "provider_kick")]
        );
        be.remove(s2);
        assert_eq!(fake.borrow().removed, [id, id2]);
    }

    #[test]
    fn provider_failure_is_fatal_and_protocol_ids_are_reserved() {
        let fake = Rc::new(RefCell::new(Fake::default()));
        assert!(Protection::start(fake.clone(), 74).is_err());
        fake.borrow_mut().failed = true;
        assert!(Protection::start(fake.clone(), 42).is_err());
        fake.borrow_mut().failed = false;
        let mut be = Protection::start(fake.clone(), 42).unwrap();
        fake.borrow_mut().failed = true;
        assert!(be.pump(1, |_| true).is_err());
    }
}
