//! Passive network observatory: listens, counts, and answers `!mesh`.
//!
//! Runs on its own thread with a bounded queue. If it falls behind, packets
//! are dropped and counted; the radio and the BBS never wait for it.

pub mod collect;
pub mod report;
pub mod store;

use crate::config::Config;
use crate::proto::packet;
use crate::text::Lang;
use collect::{Collector, Seen};
use report::{Context, Query};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::{MeshStore, Sample, DROPPED, MALFORMED};

const QUEUE: usize = 256;
pub(crate) const COMMIT_EVERY: Duration = Duration::from_secs(30);

pub enum Msg {
    /// One received packet: `snr*4`, RSSI, raw bytes.
    Packet { ts: i64, snr4: i8, rssi: i8, raw: Vec<u8> },
    /// A repeater or room server whose advert the radio has verified.
    Node { ts: i64, key: [u8; 32], kind: u8, label: String, place: Option<(i32, i32)> },
    Sample(Sample),
    Report { now: i64, query: Query, lang: Lang, done: Box<dyn FnOnce(String) + Send> },
    Stop,
}

#[derive(Clone)]
pub struct Handle {
    tx: SyncSender<Msg>,
    dropped: Arc<AtomicU64>,
}

impl Handle {
    /// Never blocks. A full queue drops the message and counts it.
    pub fn send(&self, m: Msg) {
        if self.tx.try_send(m).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Waits for the thread to take the message. Only for shutting down.
    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

pub fn start(cfg: &Config) -> crate::store::Result<(Handle, std::thread::JoinHandle<()>)> {
    let store = MeshStore::open(&cfg.mesh_db_path())?;
    let (tx, rx) = sync_channel(QUEUE);
    let dropped = Arc::new(AtomicU64::new(0));
    let mut w = Worker::new(cfg, store, dropped.clone())?;
    let thread = std::thread::Builder::new()
        .name("mesh".into())
        .stack_size(256 * 1024)
        .spawn(move || w.run(rx))
        .expect("the system can start a thread");
    Ok((Handle { tx, dropped }, thread))
}

pub struct Worker {
    cfg: Config,
    store: MeshStore,
    collector: Collector,
    dropped: Arc<AtomicU64>,
    last_error: Option<Instant>,
    upkeep_hour: i64,
}

impl Worker {
    pub fn new(cfg: &Config, store: MeshStore, dropped: Arc<AtomicU64>) -> crate::store::Result<Self> {
        let collector = Collector::new(crate::auth::random(), cfg.mesh.dedup_secs, store.next_id()?);
        Ok(Worker { cfg: cfg.clone(), store, collector, dropped, last_error: None, upkeep_hour: 0 })
    }

    fn run(&mut self, rx: Receiver<Msg>) {
        let mut commit_at = Instant::now() + COMMIT_EVERY;
        loop {
            match rx.recv_timeout(commit_at.saturating_duration_since(Instant::now())) {
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if Instant::now() >= commit_at {
                let r = self.store.commit();
                self.check(r);
                commit_at = Instant::now() + COMMIT_EVERY;
            }
        }
        let r = self.store.commit();
        self.check(r);
    }

    /// Storage trouble is logged at most once a minute and never fatal.
    fn check(&mut self, r: crate::store::Result<()>) {
        if let Err(e) = r {
            if self.last_error.map_or(true, |t| t.elapsed() > Duration::from_secs(60)) {
                crate::log!("network statistics: {e}");
                self.last_error = Some(Instant::now());
            }
        }
    }

    pub fn handle(&mut self, m: Msg) {
        let r = match m {
            Msg::Packet { ts, snr4, rssi, raw } => self.packet(ts, snr4, rssi, &raw),
            Msg::Node { ts, key, kind, label, place } => {
                self.store.heard(&key, kind, &label, ts).and_then(|()| self.store.place(&key, place))
            }
            Msg::Sample(s) => self.sample(s),
            Msg::Report { now, query, lang, done } => {
                let c = Context {
                    store: &self.store,
                    label: &self.cfg.bbs.label,
                    now,
                    sample_secs: self.cfg.mesh.sample_secs as i64,
                    max: self.cfg.mesh.report_bytes,
                };
                let r = report::write(&c, query, lang);
                done(match &r {
                    Ok(s) => s.clone(),
                    Err(_) => crate::text::OOPS.get(lang).into(),
                });
                r.map(|_| ())
            }
            Msg::Stop => Ok(()),
        };
        self.check(r);
    }

    fn packet(&mut self, ts: i64, snr4: i8, rssi: i8, raw: &[u8]) -> crate::store::Result<()> {
        let p = match packet::parse(raw) {
            Ok(p) => p,
            Err(_) => return self.store.count(ts, MALFORMED, false, 1),
        };
        self.store.count(ts, p.kind as i64, p.flood, 1)?;
        match self.collector.see(&p, ts) {
            Seen::New { group, path, hops } => {
                self.store.add_obs(group, ts, p.kind, hops, &path, rssi, snr4, raw.len())
            }
            Seen::Copy { group, first: true, .. } => self.store.add_copy(group, None),
            Seen::Copy { group, path, .. } | Seen::Alternate { group, path } => {
                self.store.add_copy(group, Some(&path))
            }
            Seen::Counted => Ok(()),
        }
    }

    fn sample(&mut self, s: Sample) -> crate::store::Result<()> {
        self.store.add_sample(&s)?;
        let lost = self.dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            self.store.count(s.ts, DROPPED, false, lost as i64)?;
        }
        if s.ts / 3600 != self.upkeep_hour {
            self.upkeep_hour = s.ts / 3600;
            let m = &self.cfg.mesh;
            self.store.roll_up(s.ts)?;
            self.store.purge(s.ts, m.observation_days, m.rollup_days, m.max_mb as i64 * 1_000_000)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use collect::tests::public;

    /// The acceptance example: three copies of one packet over two routes.
    #[test]
    fn three_copies_make_one_packet_with_one_alternate() {
        let store = MeshStore::open_memory().unwrap();
        let mut w = Worker::new(&Config::default(), store, Default::default()).unwrap();
        for path in [&[0xA3u8, 0xB7, 0x2F][..], &[0xC8, 0x2F], &[0xA3, 0xB7, 0x2F]] {
            let raw = public(b"nobody may store this", 1, path);
            w.handle(Msg::Packet { ts: 1000, snr4: 20, rssi: -90, raw });
        }
        let t = report::Totals::load(&w.store, 0).unwrap();
        assert_eq!((t.copies, t.unique), (3, 1));
        assert_eq!(report::ranked(&t.routes), [("A3>B7>2F", 1)]);
        assert_eq!(t.hubs["2F"], 1);
        assert_eq!(w.store.alternates(0).unwrap(), [((1, vec![0xC8, 0x2F]), 1)]);
    }

    #[test]
    fn a_full_queue_drops_instead_of_blocking() {
        let (tx, _rx) = sync_channel(1);
        let h = Handle { tx, dropped: Default::default() };
        for _ in 0..5 {
            h.send(Msg::Packet { ts: 0, snr4: 0, rssi: 0, raw: vec![] });
        }
        assert_eq!(h.dropped.load(Ordering::Relaxed), 4);
    }
}
