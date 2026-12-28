//! Owns the radio: one command at a time, one message in the air at a time,
//! one airtime budget for everything the BBS sends.
//!
//! Has no threads, clocks or ports of its own. Time is passed in, which makes
//! every timeout and retry testable.

use crate::bbs::{Bbs, Caller, Part, Reply};
use crate::config::Config;
use crate::mesh::{self, store::Sample};
use crate::plugin;
use crate::proto::companion::{cmd, hex, Contact, Frame, InText, Prefix, PubKey, SelfInfo};
use crate::proto::companion::{RadioStats, TYPE_CHAT, TYPE_REPEATER, TYPE_ROOM};
use crate::proto::{companion, frame, packet};
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::io::Write;
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy)]
pub struct Now {
    /// Milliseconds on a clock that never jumps.
    pub ms: u64,
    /// Wall clock, seconds since 1970.
    pub unix: i64,
}

/// Work arriving from other threads.
pub enum Event {
    /// A frame from connection number `.0`.
    Frame(u64, Vec<u8>),
    LinkDown(u64, String),
    Report { to: PubKey, text: String },
    /// What a plugin printed.
    Plugin { to: PubKey, text: String, messages: usize },
    Local { request: String, answer: Sender<String> },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Class {
    /// Answers to BBS commands: worth finding a new route for.
    Reply,
    /// Network reports: a nicety, so never flooded as a fallback.
    Report,
}

struct Job {
    to: PubKey,
    parts: VecDeque<Part>,
    class: Class,
    born: u64,
}

/// The message currently being sent.
struct Active {
    job: Job,
    sent_at: u32,
    attempt: u8,
    /// Receipts expected for every attempt so far. A late one still counts.
    acks: Vec<u32>,
    flooded: bool,
    /// When to give up waiting. `None` while a command is still running.
    due: Option<u64>,
}

enum Kind {
    Query,
    Start,
    Time,
    Contacts,
    Contact,
    Sync,
    Stats,
    ResetPath,
    Send,
    Other(Option<Sender<String>>),
}

const REPLY_MS: u64 = 5_000;
const STALE_MS: u64 = 10 * 60_000;
const HOUR_MS: u64 = 3_600_000;
const MAX_JOBS: usize = 50;
const MAX_JOBS_EACH: usize = 3;

/// Kind, name and place, from its own adverts.
type Repeater = (u8, String, Option<(i32, i32)>);

pub struct Engine {
    pub bbs: Bbs,
    cfg: Config,
    mesh: Option<mesh::Handle>,
    events: Sender<Event>,

    port: Option<Box<dyn Write + Send>>,
    failures: u32,
    queue: VecDeque<(Kind, Vec<u8>)>,
    busy: Option<(Kind, u64)>,
    radio: Option<SelfInfo>,

    /// Full keys by the six-byte prefix that messages carry. `None` means two
    /// contacts share it, so we can't tell who is writing.
    contacts: HashMap<Prefix, Option<PubKey>>,
    repeaters: HashMap<PubKey, Repeater>,
    contacts_since: u32,
    unknown: VecDeque<InText>,
    seen: VecDeque<u64>,
    hasher: RandomState,

    jobs: VecDeque<Job>,
    active: Option<Active>,
    last_sent_at: u32,
    air: VecDeque<(u64, u32)>,
    air_since_sample: u32,

    sample_at: u64,
    sample: Sample,
    last_radio: Option<RadioStats>,
}

impl Engine {
    pub fn new(cfg: Config, bbs: Bbs, mesh: Option<mesh::Handle>, events: Sender<Event>) -> Self {
        Engine {
            bbs,
            cfg,
            mesh,
            events,
            port: None,
            failures: 0,
            queue: VecDeque::new(),
            busy: None,
            radio: None,
            contacts: HashMap::new(),
            repeaters: HashMap::new(),
            contacts_since: 0,
            unknown: VecDeque::new(),
            seen: VecDeque::new(),
            hasher: RandomState::new(),
            jobs: VecDeque::new(),
            active: None,
            last_sent_at: 0,
            air: VecDeque::new(),
            air_since_sample: 0,
            sample_at: 0,
            sample: Sample::default(),
            last_radio: None,
        }
    }

    // Connection

    pub fn connected(&mut self, port: Box<dyn Write + Send>, now: Now) {
        self.port = Some(port);
        self.failures = 0;
        self.contacts_since = 0;
        self.last_radio = None;
        self.enqueue(Kind::Query, cmd::device_query());
        self.enqueue(Kind::Start, cmd::app_start());
        if self.cfg.radio.sync_clock {
            self.enqueue(Kind::Time, cmd::set_time(now.unix as u32));
        }
        self.enqueue(Kind::Contacts, cmd::get_contacts(0));
        // Collects everything that arrived while we were away
        self.enqueue(Kind::Sync, cmd::sync_next());
        if self.cfg.tx.advert_on_start {
            self.enqueue(Kind::Other(None), cmd::advert(false));
        }
        self.sample_at = now.ms;
        self.pump(now);
    }

    /// Forget the connection but keep unsent replies for the next one.
    pub fn disconnected(&mut self) {
        self.port = None;
        self.busy = None;
        self.queue.clear();
        self.unknown.clear();
        if let Some(a) = self.active.take() {
            self.jobs.push_front(a.job);
        }
    }

    /// False once the radio has stopped answering or writing to it failed.
    pub fn is_connected(&self) -> bool {
        self.port.is_some()
    }

    fn enqueue(&mut self, kind: Kind, bytes: Vec<u8>) {
        self.queue.push_back((kind, bytes));
    }

    fn write(&mut self, kind: Kind, bytes: &[u8], now: Now) {
        let framed = frame::encode(frame::TO_RADIO, bytes);
        let ok = self.port.as_mut().is_some_and(|p| p.write_all(&framed).and_then(|_| p.flush()).is_ok());
        if ok {
            self.busy = Some((kind, now.ms + REPLY_MS));
        } else {
            crate::log!("radio: write failed");
            self.disconnected();
        }
    }

    /// Start the next command, or the next message if no command is waiting.
    fn pump(&mut self, now: Now) {
        if self.port.is_none() || self.busy.is_some() {
            return;
        }
        if let Some((kind, bytes)) = self.queue.pop_front() {
            self.write(kind, &bytes, now);
        } else if self.active.is_none() {
            self.next_message(now);
        }
    }

    // Timers

    /// Handle everything that is due. Returns how long nothing else will be.
    pub fn tick(&mut self, now: Now) -> u64 {
        if self.busy.as_ref().is_some_and(|b| now.ms >= b.1) {
            let (kind, _) = self.busy.take().expect("checked above");
            self.failures += 1;
            if self.failures >= 3 {
                crate::log!("radio: not answering");
                self.disconnected();
            } else if matches!(kind, Kind::Send | Kind::ResetPath) {
                self.attempt_failed(now);
            } else if matches!(kind, Kind::Contacts) {
                self.unknown.clear();
            } else if let Kind::Other(Some(answer)) = kind {
                let _ = answer.send("The radio did not answer.".into());
            }
        }
        if self.active.as_ref().and_then(|a| a.due).is_some_and(|t| now.ms >= t) {
            self.attempt_failed(now);
        }
        if self.port.is_some() && now.ms >= self.sample_at {
            self.sample_at = now.ms + self.cfg.mesh.sample_secs * 1000;
            for n in 0..3 {
                self.enqueue(Kind::Stats, cmd::stats(n));
            }
        }
        self.jobs.retain(|j| now.ms < j.born + STALE_MS);
        self.pump(now);

        let mut next = now.ms + 60_000;
        if self.port.is_some() {
            next = next.min(self.sample_at);
        }
        if let Some((_, t)) = self.busy {
            next = next.min(t);
        }
        if let Some(t) = self.active.as_ref().and_then(|a| a.due) {
            next = next.min(t);
        }
        if !self.jobs.is_empty() && self.active.is_none() {
            // Waiting for airtime
            next = next.min(now.ms + 5_000);
        }
        next.saturating_sub(now.ms).max(1)
    }

    // Frames from the radio

    pub fn frame(&mut self, bytes: &[u8], now: Now) {
        let Some(f) = companion::parse(bytes) else { return };
        match f {
            Frame::MessagesWaiting => {
                if !self.queue.iter().any(|(k, _)| matches!(k, Kind::Sync)) {
                    self.enqueue(Kind::Sync, cmd::sync_next());
                }
            }
            Frame::Confirmed { ack, .. } => self.confirmed(ack, now),
            Frame::NewAdvert(c) => self.learn(c, now.unix),
            Frame::AdvertHeard(key) => self.advert(key, now),
            Frame::ContactsFull => crate::log!("radio: contact list is full, new people can't write to the BBS"),
            Frame::PathUpdated(_) | Frame::Other(companion::PUSH..) => {}
            reply => self.reply(reply, now),
        }
        self.pump(now);
    }

    fn reply(&mut self, f: Frame, now: Now) {
        let Some((kind, _)) = self.busy.take() else { return };
        self.failures = 0;
        match (kind, f) {
            // Contacts arrive one per frame until the end marker
            (Kind::Contacts, Frame::ContactsStart) => self.busy = Some((Kind::Contacts, now.ms + REPLY_MS)),
            (Kind::Contacts, Frame::Contact(c)) => {
                self.busy = Some((Kind::Contacts, now.ms + REPLY_MS));
                let heard = (c.lastmod as i64).min(now.unix);
                self.learn(c, heard);
            }
            (Kind::Contacts, end) => {
                if let Frame::ContactsEnd(t) = end {
                    self.contacts_since = self.contacts_since.max(t);
                }
                for t in std::mem::take(&mut self.unknown) {
                    match self.sender(&t.from) {
                        Some(key) => self.message(key, t, now),
                        None => crate::log!("message from unknown or ambiguous sender {}", hex(&t.from)),
                    }
                }
            }
            (Kind::Contact, Frame::Contact(c)) => self.learn(c, now.unix),
            (Kind::Sync, Frame::Text(t)) => {
                self.queue.push_front((Kind::Sync, cmd::sync_next()));
                self.incoming(t, now);
            }
            (Kind::Sync, Frame::OtherMessage) => self.queue.push_front((Kind::Sync, cmd::sync_next())),
            (Kind::Start, Frame::SelfInfo(i)) => {
                crate::log!(
                    "radio: {} at {:.3} MHz, {} kHz, SF{}, CR{}",
                    i.name, i.freq_khz as f64 / 1000.0, i.bw_hz as f64 / 1000.0, i.sf, i.cr
                );
                self.radio = Some(i);
            }
            (Kind::Query, Frame::DeviceInfo { model, version, .. }) => {
                crate::log!("radio: {model}, firmware {version}");
            }
            (Kind::Stats, Frame::StatsCore { uptime }) => {
                self.sample = Sample { ts: now.unix, uptime: uptime as i64, ..Default::default() };
            }
            (Kind::Stats, Frame::StatsRadio(r)) => self.radio_stats(r, now),
            (Kind::Stats, Frame::StatsPackets { recv, errors }) => {
                self.sample.recv = recv as i64;
                self.sample.errors = errors.map(i64::from);
                if let (Some(m), true) = (&self.mesh, self.sample.ts > 0) {
                    m.send(mesh::Msg::Sample(self.sample));
                }
                self.sample = Sample::default();
            }
            (Kind::Send, Frame::Sent { flood, ack, timeout_ms }) => self.sent(flood, ack, timeout_ms, now),
            (Kind::Send, Frame::Err(2)) => {
                // The radio no longer has this contact
                self.active = None;
            }
            (Kind::Send, Frame::Err(_)) => {
                if let Some(a) = &mut self.active {
                    a.due = Some(now.ms + 5_000);
                }
            }
            (Kind::ResetPath, _) => self.transmit(now),
            (Kind::Other(Some(answer)), f) => {
                let _ = answer.send(if f == Frame::Ok { "OK".into() } else { format!("The radio refused: {f:?}") });
            }
            _ => {}
        }
    }

    // People and repeaters

    fn learn(&mut self, c: Contact, heard: i64) {
        let prefix: Prefix = c.key[..6].try_into().expect("six bytes");
        self.contacts
            .entry(prefix)
            .and_modify(|k| {
                if *k != Some(c.key) {
                    *k = None;
                }
            })
            .or_insert(Some(c.key));
        if c.starred && c.kind == TYPE_CHAT {
            if let Err(e) = self.bbs.owner(c.key, heard) {
                crate::log!("storage error: {e}");
            }
        }
        if matches!(c.kind, TYPE_REPEATER | TYPE_ROOM) {
            if let Some(m) = &self.mesh {
                m.send(mesh::Msg::Node { ts: heard, key: c.key, kind: c.kind, label: c.name.clone(), place: c.place });
            }
            self.repeaters.insert(c.key, (c.kind, c.name, c.place));
        }
    }

    /// The radio only announces adverts whose signature it has checked.
    fn advert(&mut self, key: PubKey, now: Now) {
        if let Some((kind, name, place)) = self.repeaters.get(&key) {
            if let Some(m) = &self.mesh {
                m.send(mesh::Msg::Node { ts: now.unix, key, kind: *kind, label: name.clone(), place: *place });
            }
        } else if self.sender(&key[..6].try_into().expect("six bytes")).is_none() {
            self.enqueue(Kind::Contact, cmd::get_contact(&key));
        }
    }

    fn sender(&self, p: &Prefix) -> Option<PubKey> {
        self.contacts.get(p).copied().flatten()
    }

    // Incoming messages

    fn incoming(&mut self, t: InText, now: Now) {
        // Only plain text. Remote-control replies and room posts aren't for us.
        if t.kind != 0 {
            return;
        }
        // When a receipt is lost the sender's app sends the same message again
        let id = self.hasher.hash_one((t.from, t.sent_at, &t.text));
        if self.seen.contains(&id) {
            return;
        }
        self.seen.push_back(id);
        if self.seen.len() > 128 {
            self.seen.pop_front();
        }
        match self.sender(&t.from) {
            Some(key) => self.message(key, t, now),
            None => {
                if self.unknown.is_empty() {
                    let since = self.contacts_since;
                    self.queue.push_front((Kind::Contacts, cmd::get_contacts(since)));
                }
                if self.unknown.len() < 8 {
                    self.unknown.push_back(t);
                }
            }
        }
    }

    fn message(&mut self, key: PubKey, t: InText, now: Now) {
        if self.repeaters.contains_key(&key) {
            return;
        }
        let who = Caller { key, local: None, hops: t.hops, snr4: t.snr4 };
        match self.bbs.handle(&who, &t.text, now.unix) {
            Reply::Parts(parts) => self.post(key, parts, Class::Reply, now),
            Reply::Advert(parts) => {
                self.advertise(now);
                self.post(key, parts, Class::Reply, now);
            }
            Reply::Mesh(query, lang) => {
                let events = self.events.clone();
                let done = Box::new(move |text| {
                    let _ = events.send(Event::Report { to: key, text });
                });
                if let Some(m) = &self.mesh {
                    m.send(mesh::Msg::Report { now: now.unix, query, lang, done });
                }
            }
            Reply::Plugin(call) => {
                let events = self.events.clone();
                let messages = self.cfg.plugins.get(&call.name).map_or(1, |p| p.messages);
                plugin::start(&self.cfg, call, move |text| {
                    let _ = events.send(Event::Plugin { to: key, text, messages });
                });
            }
            Reply::Silent => {}
        }
    }

    pub fn report(&mut self, to: PubKey, text: String, now: Now) {
        self.post(to, vec![Part { text, mark: None }], Class::Report, now);
        self.pump(now);
    }

    pub fn plugin(&mut self, to: PubKey, text: String, messages: usize, now: Now) {
        let mut parts = crate::text::pack(&[text], self.cfg.tx.dm_bytes);
        parts.truncate(messages.min(self.cfg.tx.max_parts));
        self.post(to, parts.into_iter().map(|text| Part { text, mark: None }).collect(), Class::Reply, now);
        self.pump(now);
    }

    // Outgoing messages

    fn post(&mut self, to: PubKey, parts: Vec<Part>, class: Class, now: Now) {
        let waiting = self.jobs.iter().filter(|j| j.to == to).count();
        if parts.is_empty() || waiting >= MAX_JOBS_EACH || self.jobs.len() >= MAX_JOBS {
            return;
        }
        self.jobs.push_back(Job { to, parts: parts.into(), class, born: now.ms });
    }

    /// Time on air for a direct message with this much text.
    fn cost(&self, len: usize) -> u32 {
        let (sf, bw, cr) = self.radio.as_ref().map_or((10, 250_000, 5), |r| (r.sf, r.bw_hz, r.cr));
        // Header, path, addresses and code, then the encrypted blocks
        let size = 2 + 4 + 4 + (5 + len).div_ceil(16) * 16;
        packet::airtime_ms(size, sf, bw, cr)
    }

    pub fn airtime_used(&self, now: Now) -> u32 {
        self.air.iter().filter(|a| now.ms < a.0 + HOUR_MS).map(|a| a.1).sum()
    }

    fn airtime_limit(&self) -> u32 {
        (HOUR_MS as f64 * self.cfg.tx.max_airtime_percent / 100.0) as u32
    }

    fn spend(&mut self, ms: u32, now: Now) {
        while self.air.front().is_some_and(|a| now.ms >= a.0 + HOUR_MS) {
            self.air.pop_front();
        }
        self.air.push_back((now.ms, ms));
    }

    /// Tell the network we exist, if the airtime limit allows it.
    fn advertise(&mut self, now: Now) {
        let (sf, bw, cr) = self.radio.as_ref().map_or((10, 250_000, 5), |r| (r.sf, r.bw_hz, r.cr));
        let cost = packet::airtime_ms(120, sf, bw, cr);
        if self.port.is_some() && self.airtime_used(now) + cost <= self.airtime_limit() {
            self.air_since_sample += cost;
            self.spend(cost, now);
            self.enqueue(Kind::Other(None), cmd::advert(true));
        }
    }

    fn affordable(&self, len: usize, now: Now) -> bool {
        self.airtime_used(now) + self.cost(len) <= self.airtime_limit()
    }

    fn next_message(&mut self, now: Now) {
        let Some(j) = self.jobs.front() else { return };
        if !self.affordable(j.parts[0].text.len(), now) {
            return;
        }
        let job = self.jobs.pop_front().expect("checked above");
        // Receivers may treat two messages with the same time as one
        self.last_sent_at = (now.unix as u32).max(self.last_sent_at.wrapping_add(1));
        let sent_at = self.last_sent_at;
        self.active = Some(Active { job, sent_at, attempt: 0, acks: vec![], flooded: false, due: None });
        self.transmit(now);
    }

    fn transmit(&mut self, now: Now) {
        let Some(a) = &self.active else { return };
        let to: Prefix = a.job.to[..6].try_into().expect("six bytes");
        let bytes = cmd::send_text(&to, a.sent_at, a.attempt, &a.job.parts[0].text);
        self.write(Kind::Send, &bytes, now);
    }

    fn sent(&mut self, flood: bool, ack: u32, timeout_ms: u32, now: Now) {
        let Some(a) = &mut self.active else { return };
        a.acks.push(ack);
        a.flooded = flood;
        a.due = Some(now.ms + (timeout_ms as u64 * 6 / 5).clamp(1_000, 60_000));
        let len = a.job.parts[0].text.len();
        let cost = self.cost(len);
        self.air_since_sample += cost;
        self.spend(cost, now);
    }

    /// No receipt in time, or the radio didn't answer: retry or give up.
    fn attempt_failed(&mut self, now: Now) {
        let Some(a) = &mut self.active else { return };
        a.due = None;
        a.attempt += 1;
        let (attempt, flooded, to) = (a.attempt, a.flooded, a.job.to);
        let len = a.job.parts[0].text.len();
        let most = match a.job.class {
            Class::Report => 2,
            Class::Reply if flooded => 2,
            Class::Reply => 4,
        };
        if attempt >= most || !self.affordable(len, now) {
            crate::log!("no receipt from {} after {attempt} tries", hex(&to[..4]));
            self.active = None;
        } else if attempt == 3 {
            // Three tries on the known route failed, so let it find a new one
            self.write(Kind::ResetPath, &cmd::reset_path(&to), now);
        } else if self.busy.is_none() {
            self.transmit(now);
        } else {
            a_moment(&mut self.active, now);
        }
    }

    fn confirmed(&mut self, ack: u32, now: Now) {
        // A receipt for anything but the message in the air is not ours to use
        if !self.active.as_ref().is_some_and(|a| a.acks.contains(&ack)) {
            return;
        }
        let mut job = self.active.take().expect("checked above").job;
        if let Some(mark) = job.parts.pop_front().and_then(|p| p.mark) {
            if let Err(e) = self.bbs.delivered(mark) {
                crate::log!("storage error: {e}");
            }
        }
        if !job.parts.is_empty() {
            // Take turns, so one long reply doesn't hold everyone up
            job.born = now.ms;
            self.jobs.push_back(job);
        }
    }

    // Radio statistics

    fn radio_stats(&mut self, r: RadioStats, now: Now) {
        self.sample.noise = r.noise as i64;
        self.sample.rx_air = r.rx_air as i64;
        self.sample.tx_air = r.tx_air as i64;
        // The radio also sends receipts we don't see. Its own counter knows.
        if let Some(last) = self.last_radio {
            let real = r.tx_air.saturating_sub(last.tx_air).saturating_mul(1000);
            if real > self.air_since_sample {
                self.spend(real - self.air_since_sample, now);
            }
        }
        self.air_since_sample = 0;
        self.last_radio = Some(r);
    }

    // Requests from the command line, over a socket only the owner can open

    pub fn local(&mut self, request: &str, answer: Sender<String>, now: Now) {
        let (word, rest) = request.trim().split_once(' ').unwrap_or((request.trim(), ""));
        let text = match word {
            "as" => {
                let (name, text) = rest.split_once(' ').unwrap_or((rest, "H"));
                match self.bbs.store.user_by_name(name) {
                    Ok(Some(u)) => {
                        let who = Caller { local: Some(u.id), ..Default::default() };
                        let reply = self.bbs.handle(&who, text, now.unix);
                        if matches!(reply, Reply::Advert(_)) {
                            self.advertise(now);
                            self.pump(now);
                        }
                        match reply {
                            Reply::Parts(p) | Reply::Advert(p) => {
                                for m in p.iter().filter_map(|p| p.mark) {
                                    let _ = self.bbs.delivered(m);
                                }
                                p.into_iter().map(|p| p.text).collect::<Vec<_>>().join("\n")
                            }
                            Reply::Mesh(query, lang) => {
                                if let Some(m) = &self.mesh {
                                    let done = Box::new(move |t| drop(answer.send(t)));
                                    m.send(mesh::Msg::Report { now: now.unix, query, lang, done });
                                }
                                return;
                            }
                            Reply::Plugin(call) => {
                                plugin::start(&self.cfg, call, move |t| drop(answer.send(t)));
                                return;
                            }
                            Reply::Silent => "(no reply)".into(),
                        }
                    }
                    Ok(None) => format!("No account named {name}."),
                    Err(e) => format!("Storage error: {e}"),
                }
            }
            "status" => self.status(now),
            "advert" if self.port.is_some() => {
                self.enqueue(Kind::Other(Some(answer)), cmd::advert(rest == "flood"));
                self.pump(now);
                return;
            }
            "advert" => "The radio is not connected.".into(),
            _ => "Unknown request.".into(),
        };
        let _ = answer.send(text);
    }

    fn status(&self, now: Now) -> String {
        let radio = match (&self.radio, &self.port) {
            (_, None) => "not connected".into(),
            (None, _) => "connecting".into(),
            (Some(r), _) => format!(
                "{} ({}), {:.3} MHz SF{}", r.name, hex(&r.key[..4]), r.freq_khz as f64 / 1000.0, r.sf
            ),
        };
        format!(
            "Radio: {radio}\nContacts: {}, repeaters: {}\nWaiting to send: {}\nAirtime this hour: {:.1} of {:.1} s",
            self.contacts.len(),
            self.repeaters.len(),
            self.jobs.len() + usize::from(self.active.is_some()),
            self.airtime_used(now) as f64 / 1000.0,
            self.airtime_limit() as f64 / 1000.0,
        )
    }
}

/// Try again shortly, when another command is using the radio.
fn a_moment(active: &mut Option<Active>, now: Now) {
    if let Some(a) = active {
        a.attempt -= 1;
        a.due = Some(now.ms + 200);
    }
}
