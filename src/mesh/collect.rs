//! Turns raw received packets into observations.
//!
//! Only two kinds of traffic have their route kept: adverts from repeaters and
//! room servers, and text on the well-known Public channel. Everything else is
//! counted by type and forgotten. Payloads are never stored.

use crate::proto::packet::{self, Packet};
use blake2::digest::{consts::U8, KeyInit, Mac};
use blake2::Blake2sMac;
use hmac::Hmac;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};

/// The key every MeshCore client ships with for the Public channel.
const PUBLIC_KEY: [u8; 16] = [
    0x8b, 0x33, 0x87, 0xe9, 0xc5, 0xcd, 0xea, 0x6a, 0xc9, 0xe5, 0xed, 0xba, 0xa1, 0x15, 0xcd, 0x72,
];

/// Most packets remembered for deduplication at once.
const MAX_GROUPS: usize = 4096;

pub type Path = (u8, Vec<u8>);

#[derive(Debug, PartialEq)]
pub enum Seen {
    /// First copy of a packet: a new observation.
    New { group: u64, path: Path, hops: u8 },
    /// Another copy by a route already seen for this packet.
    Copy { group: u64, path: Path, first: bool },
    /// Another copy by a new route.
    Alternate { group: u64, path: Path },
    /// Not a kind whose route we keep.
    Counted,
}

struct Group {
    id: u64,
    first: Path,
    others: Vec<Path>,
}

pub struct Collector {
    key: [u8; 32],
    window: i64,
    public_hash: u8,
    groups: HashMap<u64, Group>,
    order: VecDeque<(i64, u64)>,
    next: u64,
}

impl Collector {
    /// `next` is the first observation number to hand out.
    pub fn new(key: [u8; 32], window: i64, next: u64) -> Self {
        Collector {
            key,
            window,
            public_hash: Sha256::digest(PUBLIC_KEY)[0],
            groups: HashMap::new(),
            order: VecDeque::new(),
            next,
        }
    }

    pub fn see(&mut self, p: &Packet, now: i64) -> Seen {
        if !p.flood || !self.keeps_route(p) {
            return Seen::Counted;
        }
        while let Some(&(t, print)) = self.order.front() {
            if now - t < self.window && self.order.len() < MAX_GROUPS {
                break;
            }
            self.order.pop_front();
            self.groups.remove(&print);
        }
        let print = self.fingerprint(p);
        let path = (p.width, p.path.to_vec());
        if let Some(g) = self.groups.get_mut(&print) {
            let group = g.id;
            if g.first == path {
                return Seen::Copy { group, path, first: true };
            }
            if g.others.contains(&path) {
                return Seen::Copy { group, path, first: false };
            }
            g.others.push(path.clone());
            return Seen::Alternate { group, path };
        }
        let id = self.next;
        self.next += 1;
        self.groups.insert(print, Group { id, first: path.clone(), others: Vec::new() });
        self.order.push_back((now, print));
        Seen::New { group: id, path, hops: p.hops }
    }

    fn keeps_route(&self, p: &Packet) -> bool {
        match p.kind {
            packet::ADVERT => matches!(packet::advert_type(p.payload), Some(2 | 3)),
            packet::GROUP_TEXT => p.version == 0 && self.is_public(p.payload),
            _ => false,
        }
    }

    /// Checks the message code, not just the one-byte channel hash, which
    /// other channels share.
    fn is_public(&self, payload: &[u8]) -> bool {
        let Some((head, body)) = payload.split_at_checked(3) else { return false };
        if head[0] != self.public_hash || body.is_empty() || body.len() % 16 != 0 {
            return false;
        }
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&PUBLIC_KEY).expect("any key length");
        mac.update(body);
        mac.finalize().into_bytes()[..2] == head[1..3]
    }

    /// Identifies copies of a packet without keeping it. The key is random for
    /// every run and never stored. The route is left out because it changes.
    fn fingerprint(&self, p: &Packet) -> u64 {
        let mut mac =
            <Blake2sMac<U8> as KeyInit>::new_from_slice(&self.key).expect("32-byte key");
        mac.update(&[p.kind, p.version]);
        mac.update(p.payload);
        u64::from_le_bytes(mac.finalize().into_bytes().into())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A Public channel packet with this body, sent along this path.
    pub fn public(body: &[u8], width: u8, path: &[u8]) -> Vec<u8> {
        let mut body = body.to_vec();
        body.resize(body.len().max(1).div_ceil(16) * 16, 0);
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&PUBLIC_KEY).unwrap();
        mac.update(&body);
        let code = mac.finalize().into_bytes();
        let hops = path.len() as u8 / width;
        let mut raw = vec![packet::GROUP_TEXT << 2 | 1, (width - 1) << 6 | hops];
        raw.extend(path);
        raw.push(Sha256::digest(PUBLIC_KEY)[0]);
        raw.extend(&code[..2]);
        raw.extend(body);
        raw
    }

    fn see(c: &mut Collector, raw: &[u8], now: i64) -> Seen {
        c.see(&packet::parse(raw).unwrap(), now)
    }

    #[test]
    fn copies_routes_and_window() {
        let mut c = Collector::new([1; 32], 300, 1);
        let a = public(b"hello", 1, &[0xA3, 0xB7, 0x2F]);
        let b = public(b"hello", 1, &[0xC8, 0x2F]);
        assert!(matches!(see(&mut c, &a, 0), Seen::New { group: 1, hops: 3, .. }));
        assert!(matches!(see(&mut c, &b, 5), Seen::Alternate { group: 1, .. }));
        assert!(matches!(see(&mut c, &a, 9), Seen::Copy { group: 1, first: true, .. }));
        assert!(matches!(see(&mut c, &b, 299), Seen::Copy { group: 1, first: false, .. }));
        // The window runs from the first copy
        assert!(matches!(see(&mut c, &a, 300), Seen::New { group: 2, .. }));
    }

    #[test]
    fn different_payloads_are_never_merged() {
        let mut c = Collector::new([1; 32], 300, 1);
        see(&mut c, &public(b"one", 1, &[1]), 0);
        assert!(matches!(see(&mut c, &public(b"two", 1, &[1]), 0), Seen::New { group: 2, .. }));
    }

    #[test]
    fn private_and_direct_traffic_is_only_counted() {
        let mut c = Collector::new([1; 32], 300, 1);
        // Same channel hash, wrong message code: someone else's channel
        let mut other = public(b"secret", 1, &[1]);
        other[4] ^= 1;
        assert_eq!(see(&mut c, &other, 0), Seen::Counted);
        // A direct message
        assert_eq!(see(&mut c, &[2 << 2 | 1, 1, 9, 1, 2, 3, 4], 0), Seen::Counted);
        // The public packet again, but on a direct route
        let mut direct = public(b"x", 1, &[1]);
        direct[0] = packet::GROUP_TEXT << 2 | 2;
        assert_eq!(see(&mut c, &direct, 0), Seen::Counted);
        // A person's advert is not kept, a repeater's is
        for (kind, kept) in [(1u8, false), (2, true)] {
            let mut advert = vec![packet::ADVERT << 2 | 1, 0];
            advert.extend([kind; 100]);
            advert.push(0x80 | kind);
            assert_eq!(see(&mut c, &advert, 0) != Seen::Counted, kept);
        }
    }

    #[test]
    fn memory_stays_bounded() {
        let mut c = Collector::new([1; 32], 3600, 1);
        for i in 0..6000u32 {
            see(&mut c, &public(&i.to_le_bytes(), 1, &[1]), 0);
        }
        assert!(c.groups.len() <= MAX_GROUPS && c.order.len() <= MAX_GROUPS);
    }
}
