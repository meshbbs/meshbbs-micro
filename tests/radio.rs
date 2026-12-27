//! The engine against a simulated radio, including every serious failure
//! found while auditing an earlier BBS.

use meshbbs::bbs::Bbs;
use meshbbs::config::Config;
use meshbbs::engine::{Engine, Event, Now};
use meshbbs::proto::frame::{Decoder, TO_RADIO};
use meshbbs::store::{Level, Store, LOBBY, MAIL};
use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Wire(Arc<Mutex<Vec<u8>>>);

impl Write for Wire {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct World {
    e: Engine,
    events: Receiver<Event>,
    wire: Wire,
    decoder: Decoder,
    now: Now,
    contacts: Vec<u8>,
    inbox: VecDeque<Vec<u8>>,
    unreachable: HashSet<u8>,
    /// Favourites in the radio's own contact list.
    starred: HashSet<u8>,
    dead: bool,
    clock: u32,
    acks: u32,
    /// (recipient, attempt, text) of everything transmitted.
    sent: Vec<(u8, u8, String)>,
    resets: usize,
    adverts: usize,
}

fn key(n: u8) -> [u8; 32] {
    [n; 32]
}

fn contact(code: u8, n: u8) -> Vec<u8> {
    let mut f = vec![code];
    f.extend(key(n));
    f.extend([1, 0, 0]);
    f.extend([0; 64]);
    let mut name = format!("radio{n}").into_bytes();
    name.resize(32, 0);
    f.extend(name);
    f.extend([0; 16]);
    f
}

impl World {
    fn new(edit: impl FnOnce(&mut Config)) -> World {
        let mut cfg = Config::default();
        cfg.bbs.require_verify = false;
        cfg.mesh.enabled = false;
        cfg.tx.commands_per_min = 100;
        edit(&mut cfg);
        let bbs = Bbs::new(cfg.clone(), Store::open_memory().unwrap()).unwrap();
        let (tx, events) = channel();
        World {
            e: Engine::new(cfg, bbs, None, tx),
            events,
            wire: Wire::default(),
            decoder: Decoder::new(TO_RADIO),
            now: Now { ms: 0, unix: 1_800_000_000 },
            contacts: vec![1, 2, 3],
            inbox: VecDeque::new(),
            unreachable: HashSet::new(),
            starred: HashSet::new(),
            dead: false,
            clock: 0,
            acks: 0,
            sent: vec![],
            resets: 0,
            adverts: 0,
        }
    }

    fn connect(&mut self) {
        self.e.connected(Box::new(self.wire.clone()), self.now);
        self.settle();
    }

    /// Two registered people, already connected.
    fn pair() -> World {
        let mut w = World::new(|_| {});
        w.connect();
        w.dm(1, "REGISTER alice");
        w.dm(2, "REGISTER bob");
        w.sent.clear();
        w
    }

    /// Let the radio answer until neither side has anything to say.
    fn settle(&mut self) {
        loop {
            let bytes = std::mem::take(&mut *self.wire.0.lock().unwrap());
            if bytes.is_empty() || self.dead {
                return;
            }
            let mut commands = Vec::new();
            self.decoder.push(&bytes, |f| commands.push(f.to_vec()));
            for c in commands {
                for reply in self.answer(&c) {
                    self.e.frame(&reply, self.now);
                }
            }
        }
    }

    fn answer(&mut self, c: &[u8]) -> Vec<Vec<u8>> {
        match c[0] {
            22 => vec![vec![13; 82]],
            1 => {
                let mut f = vec![5, 1, 22, 22];
                f.extend(key(9));
                f.extend([0; 12]);
                f.extend(869_618u32.to_le_bytes());
                f.extend(62_500u32.to_le_bytes());
                f.extend([8, 8]);
                f.extend(b"BBS");
                vec![f]
            }
            4 => {
                let mut v = vec![vec![2, 0, 0, 0, 0]];
                v.extend(self.contacts.iter().map(|n| {
                    let mut c = contact(3, *n);
                    c[34] = self.starred.contains(n) as u8;
                    c
                }));
                v.push(vec![4, 0, 0, 0, 0]);
                v
            }
            7 => {
                self.adverts += 1;
                vec![vec![0]]
            }
            10 => vec![self.inbox.pop_front().unwrap_or(vec![10])],
            13 => {
                self.resets += 1;
                vec![vec![0]]
            }
            2 => {
                let (to, attempt) = (c[7], c[2]);
                self.sent.push((to, attempt, String::from_utf8(c[13..].to_vec()).unwrap()));
                self.acks += 1;
                let ack = self.acks.to_le_bytes();
                let mut f = vec![6, 0];
                f.extend(ack);
                f.extend(4000u32.to_le_bytes());
                let mut v = vec![f];
                if !self.unreachable.contains(&to) {
                    v.push([&[0x82][..], &ack, &[0; 4]].concat());
                }
                v
            }
            56 => vec![vec![1, 1]],
            _ => vec![vec![0]],
        }
    }

    fn queue_dm(&mut self, from: u8, sent_at: u32, text: &str) {
        let mut f = vec![16, 20, 0, 0];
        f.extend([from; 6]);
        f.extend([0xFF, 0]);
        f.extend(sent_at.to_le_bytes());
        f.extend(text.as_bytes());
        self.inbox.push_back(f);
    }

    fn arrive(&mut self) {
        self.e.frame(&[0x83], self.now);
        self.settle();
    }

    fn dm(&mut self, from: u8, text: &str) {
        self.clock += 1;
        self.queue_dm(from, self.clock, text);
        self.arrive();
    }

    fn pass(&mut self, ms: u64) {
        let end = self.now.ms + ms;
        while self.now.ms < end {
            let step = self.e.tick(self.now).min(end - self.now.ms);
            self.settle();
            self.now.ms += step;
            self.now.unix = 1_800_000_000 + self.now.ms as i64 / 1000;
        }
        self.e.tick(self.now);
        self.settle();
    }

    fn user(&self, name: &str) -> i64 {
        self.e.bbs.store.user_by_name(name).unwrap().unwrap().id
    }
}

#[test]
fn post_and_read_over_the_radio() {
    let mut w = World::pair();
    w.dm(1, "E Hello mesh");
    w.dm(2, "N");
    assert_eq!(w.sent[0], (1, 0, "Posted #1 in Lobby.".into()));
    assert_eq!(w.sent[1], (2, 0, "#1 alice 1m: Hello mesh".into()));
    assert_eq!(w.e.bbs.store.unread(w.user("bob"), LOBBY).unwrap(), 0);
}

/// Audit H1: one person's receipt marked another person's mail as delivered.
#[test]
fn someone_elses_receipt_never_marks_mail_as_read() {
    let mut w = World::pair();
    w.dm(1, "C Mail");
    w.dm(1, "E bob the only copy");
    w.sent.clear();
    w.unreachable.insert(2);
    w.dm(2, "M");
    w.dm(1, "WHOAMI");
    // A receipt that belongs to nothing we sent
    w.e.frame(&[0x82, 0xEE, 0xEE, 0xEE, 0xEE, 0, 0, 0, 0], w.now);
    w.pass(120_000);
    assert!(w.sent.iter().any(|s| s.0 == 1), "alice still gets her answer");
    assert_eq!(w.e.bbs.store.unread(w.user("bob"), MAIL).unwrap(), 1);
    // Back in range, he can read it
    w.unreachable.clear();
    w.dm(2, "M");
    assert!(w.sent.last().unwrap().2.contains("the only copy"));
    assert_eq!(w.e.bbs.store.unread(w.user("bob"), MAIL).unwrap(), 0);
}

/// Audit H2: long messages lost their ending.
#[test]
fn long_messages_arrive_whole() {
    let mut w = World::pair();
    w.dm(1, "E");
    let text: Vec<String> = (0..80).map(|i| format!("word{i:02}")).collect();
    for chunk in text.chunks(18) {
        w.dm(1, &chunk.join(" "));
    }
    w.dm(1, ".");
    w.sent.clear();
    w.dm(2, "N");
    let got: Vec<&str> = w.sent.iter().map(|s| s.2.as_str()).collect();
    assert!(got.len() > 1 && got.iter().all(|m| m.len() <= 150));
    let got = got.join(" ");
    assert!(text.iter().all(|word| got.contains(word)), "{got}");
}

/// Audit M1: a lost receipt made the sender's app post twice.
#[test]
fn a_repeated_message_counts_once() {
    let mut w = World::pair();
    for _ in 0..3 {
        w.queue_dm(1, 500, "E only once");
        w.arrive();
    }
    assert_eq!(w.e.bbs.store.stats().unwrap().2, 1);
    assert_eq!(w.sent.len(), 1);
}

/// Audit M5 and M6: retry limits, new routes, and messages left on the radio.
#[test]
fn replies_retry_then_look_for_a_new_route() {
    let mut w = World::pair();
    w.unreachable.insert(1);
    w.dm(1, "K");
    w.pass(120_000);
    let attempts: Vec<u8> = w.sent.iter().map(|s| s.1).collect();
    assert_eq!((attempts, w.resets), (vec![0, 1, 2, 3], 1));
}

#[test]
fn reports_never_look_for_a_new_route() {
    let mut w = World::pair();
    w.unreachable.insert(1);
    w.e.report(key(1), "Routes".into(), w.now);
    w.settle();
    w.pass(120_000);
    assert_eq!((w.sent.len(), w.resets), (2, 0));
}

#[test]
fn everything_waiting_on_the_radio_is_read_at_startup() {
    let mut w = World::new(|_| {});
    w.queue_dm(1, 1, "REGISTER alice");
    for i in 2..7 {
        w.queue_dm(1, i, "E waiting");
    }
    w.connect();
    w.pass(60_000);
    assert_eq!(w.e.bbs.store.stats().unwrap().2, 5);
}

#[test]
fn silent_for_two_days_when_nobody_writes() {
    let mut w = World::pair();
    // Unread mail and posts must not cause any traffic
    w.dm(1, "E news");
    w.dm(1, "C Mail");
    w.dm(1, "E bob hi");
    w.sent.clear();
    w.pass(48 * 3_600_000);
    assert_eq!((w.sent.len(), w.adverts), (0, 0));
}

#[test]
fn airtime_budget_holds_and_recovers() {
    let mut w = World::new(|c| c.tx.max_airtime_percent = 0.2);
    w.connect();
    w.dm(1, "REGISTER alice");
    for _ in 0..30 {
        w.dm(1, "H");
        w.pass(1_000);
    }
    let first = w.sent.len();
    assert!(w.e.airtime_used(w.now) <= 7_200 && first < 10, "{first}");
    w.pass(3_600_000);
    w.dm(1, "H");
    assert!(w.sent.len() > first);
}

#[test]
fn a_dead_radio_is_noticed_and_replies_survive_it() {
    let mut w = World::pair();
    w.dead = true;
    w.queue_dm(1, 900, "K");
    w.pass(300_000);
    assert!(!w.e.is_connected());
    w.dead = false;
    w.wire.0.lock().unwrap().clear();
    w.connect();
    w.pass(5_000);
    assert!(w.sent.iter().any(|s| s.2.contains("Lobby")));
}

#[test]
fn whoever_holds_the_radio_is_sysop() {
    let mut w = World::new(|c| c.bbs.require_verify = true);
    w.starred.insert(1);
    w.connect();
    w.dm(1, "REGISTER alice");
    assert!(w.sent[0].2.contains("You are the sysop"), "{}", w.sent[0].2);
    w.dm(2, "REGISTER bob");
    assert!(w.sent[1].2.contains("approve"));
    w.dm(1, "P");
    assert!(w.sent[2].2.contains("bob"));
    let level = |w: &World, n| w.e.bbs.store.user_by_name(n).unwrap().unwrap().level;
    assert!(level(&w, "alice") == Level::Sysop && level(&w, "bob") == Level::Unapproved);
    // Starred later, with the app
    w.starred.insert(2);
    w.e.disconnected();
    w.connect();
    assert!(level(&w, "bob") == Level::Sysop);
}

#[test]
fn announcing_is_for_the_sysop_and_costs_airtime() {
    let mut w = World::new(|_| {});
    w.starred.insert(1);
    w.connect();
    w.dm(1, "REGISTER alice");
    w.dm(2, "REGISTER bob");
    w.dm(2, ".AD");
    assert_eq!(w.adverts, 0);
    w.dm(1, ".AD");
    assert!(w.adverts == 1 && w.sent.last().unwrap().2.contains("Announced"));
    for _ in 0..300 {
        w.dm(1, ".AD");
        w.pass(1_000);
    }
    assert!(w.adverts > 20 && w.e.airtime_used(w.now) <= 180_000, "{}", w.adverts);
}

#[test]
fn a_new_contact_is_looked_up_before_answering() {
    let mut w = World::pair();
    w.contacts.push(7);
    w.dm(7, "hello?");
    assert!(w.sent[0].0 == 7 && w.sent[0].2.contains("REGISTER"));
}

#[test]
fn two_bots_cannot_greet_each_other_forever() {
    let mut w = World::pair();
    for _ in 0..20 {
        w.dm(3, "I am also a bot");
    }
    assert_eq!(w.sent.len(), 2);
}

#[test]
fn local_requests_work_without_a_radio() {
    let mut w = World::new(|_| {});
    w.e.bbs.store.create_user("root", Level::Sysop, 0).unwrap();
    let (tx, rx) = channel();
    w.e.local("as root .C Net", tx.clone(), w.now);
    assert_eq!(rx.recv().unwrap(), "Room Net is number 6.");
    w.e.local("status", tx, w.now);
    assert!(rx.recv().unwrap().starts_with("Radio: not connected"));
    assert!(w.events.try_recv().is_err());
}
