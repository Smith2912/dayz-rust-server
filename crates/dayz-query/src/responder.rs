//! Classify packets on a shared Steamworks/A2S socket. Only one responder
//! gets each request. Public replies larger than a challenge require proof
//! that the caller can receive packets at its source address.
use std::{
    hash::{BuildHasher, RandomState},
    net::IpAddr,
};

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Info,
    Rules,
    Player,
    Challenge([u8; 4]),
    Steam,
    Ignore,
}

#[derive(Default)]
pub struct Challenges(RandomState);

impl Challenges {
    fn cookie(&self, ip: IpAddr, window: u64) -> [u8; 4] {
        // The launcher may change source ports between challenge and retry.
        let hash = self.0.hash_one((ip, window)) as u32;
        hash.clamp(1, u32::MAX - 1).to_le_bytes()
    }

    pub fn classify(&self, ip: IpAddr, seconds: u64, public: bool, packet: &[u8]) -> Request {
        let (kind, supplied) = match packet {
            [255, 255, 255, 255, 0x54, ..] => match crate::decode_info_request(packet) {
                Ok(_) if !public => return Request::Info,
                Ok(cookie) => (Request::Info, cookie),
                Err(_) => return Request::Ignore,
            },
            [255, 255, 255, 255, ty @ (0x55 | 0x56), rest @ ..] => {
                let Ok(cookie) = rest.try_into() else {
                    return Request::Ignore;
                };
                (
                    if *ty == 0x55 {
                        Request::Player
                    } else {
                        Request::Rules
                    },
                    Some(cookie),
                )
            }
            [] => return Request::Ignore,
            _ if public => return Request::Steam,
            _ => return Request::Ignore,
        };
        let window = seconds / 30;
        let current = self.cookie(ip, window);
        if supplied == Some(current)
            || (window != 0 && supplied == Some(self.cookie(ip, window - 1)))
        {
            kind
        } else {
            Request::Challenge(current)
        }
    }
}

#[test]
fn public_queries_require_fresh_source_bound_challenges() {
    use crate::info_request;
    let c = Challenges::default();
    let ip = [192, 0, 2, 1].into();
    let other = [192, 0, 2, 2].into();
    let plain = info_request(None);
    assert_eq!(c.classify(ip, 29, false, &plain), Request::Info);
    let Request::Challenge(cookie) = c.classify(ip, 29, true, &plain) else {
        panic!()
    };
    assert_ne!(cookie, [255; 4]);
    assert_ne!(cookie, [0; 4]);
    let retry = info_request(Some(cookie));
    assert_eq!(c.classify(ip, 30, true, &retry), Request::Info);
    assert!(matches!(
        c.classify(ip, 60, true, &retry),
        Request::Challenge(_)
    ));
    assert!(matches!(
        c.classify(other, 30, true, &retry),
        Request::Challenge(_)
    ));
    for (ty, kind) in [(0x55, Request::Player), (0x56, Request::Rules)] {
        let mut pkt = vec![255, 255, 255, 255, ty];
        assert_eq!(c.classify(ip, 30, true, &pkt), Request::Ignore);
        pkt.extend(cookie);
        assert_eq!(c.classify(ip, 30, true, &pkt), kind);
        pkt[5..].fill(255);
        assert!(matches!(
            c.classify(ip, 30, false, &pkt),
            Request::Challenge(_)
        ));
    }
    assert_eq!(c.classify(ip, 30, true, b"other"), Request::Steam);
    assert_eq!(c.classify(ip, 30, false, b"other"), Request::Ignore);
    assert_eq!(c.classify(ip, 30, true, &plain[..6]), Request::Ignore);
}
