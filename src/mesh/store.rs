//! Statistics database. Separate from the BBS so a problem here can't touch
//! accounts or messages.

use super::collect::Path;
use crate::store::{migrate, tune, Result};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

pub struct MeshStore {
    db: Connection,
    open: bool,
}

const SCHEMA: &[&str] = &["
CREATE TABLE nodes(
  pubkey BLOB PRIMARY KEY, kind INTEGER NOT NULL, label TEXT NOT NULL,
  first_seen INTEGER NOT NULL, last_seen INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE obs(
  id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, kind INTEGER NOT NULL, width INTEGER NOT NULL,
  hops INTEGER NOT NULL, path BLOB NOT NULL, rssi INTEGER NOT NULL, snr4 INTEGER NOT NULL,
  len INTEGER NOT NULL, copies INTEGER NOT NULL DEFAULT 1);
CREATE INDEX obs_ts ON obs(ts);
CREATE TABLE alts(
  obs INTEGER NOT NULL REFERENCES obs(id) ON DELETE CASCADE, width INTEGER NOT NULL,
  path BLOB NOT NULL, copies INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY(obs, width, path)) WITHOUT ROWID;
CREATE TABLE samples(
  ts INTEGER PRIMARY KEY, uptime INTEGER NOT NULL, noise INTEGER NOT NULL,
  rx_air INTEGER NOT NULL, tx_air INTEGER NOT NULL, recv INTEGER NOT NULL, errors INTEGER);
CREATE TABLE traffic(
  hour INTEGER NOT NULL, kind INTEGER NOT NULL, flood INTEGER NOT NULL, n INTEGER NOT NULL,
  PRIMARY KEY(hour, kind, flood)) WITHOUT ROWID;
CREATE TABLE rollup(
  hour INTEGER NOT NULL, metric TEXT NOT NULL, item TEXT NOT NULL, n INTEGER NOT NULL,
  PRIMARY KEY(hour, metric, item)) WITHOUT ROWID;
", "
ALTER TABLE nodes ADD lat INTEGER;
ALTER TABLE nodes ADD lon INTEGER;
"];

/// Pseudo packet types in the traffic table.
pub const MALFORMED: i64 = -1;
pub const DROPPED: i64 = -2;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Sample {
    pub ts: i64,
    pub uptime: i64,
    pub noise: i64,
    pub rx_air: i64,
    pub tx_air: i64,
    pub recv: i64,
    pub errors: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Obs {
    pub width: u8,
    pub hops: u8,
    pub path: Vec<u8>,
    pub copies: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub key: Vec<u8>,
    pub kind: u8,
    pub label: String,
    pub last_seen: i64,
    /// Millionths of a degree, from its own adverts.
    pub place: Option<(i32, i32)>,
}

/// What the radio was doing over a period, counting only time we were
/// connected to it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Coverage {
    pub secs: i64,
    pub rx_air: i64,
    pub noise: Option<i64>,
}

impl MeshStore {
    pub fn open(path: &std::path::Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    /// Only to look at it, so that this works while the board collects: it keeps
    /// a transaction open for up to half a minute, and nobody else can write then.
    pub fn read(path: &std::path::Path) -> Result<Self> {
        if path.exists() {
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.execute_batch("PRAGMA cache_size=-512; PRAGMA busy_timeout=3000;")?;
            let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            if version == SCHEMA.len() as i64 {
                return Ok(MeshStore { db, open: false });
            }
        }
        Self::open(path)
    }

    pub fn open_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut db: Connection) -> Result<Self> {
        db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        tune(&db)?;
        migrate(&mut db, SCHEMA)?;
        Ok(MeshStore { db, open: false })
    }

    /// Writes are grouped into one transaction every so often, which is far
    /// kinder to an SD card than one per packet.
    fn write(&mut self) -> Result<&Connection> {
        if !self.open {
            self.db.execute_batch("BEGIN")?;
            self.open = true;
        }
        Ok(&self.db)
    }

    pub fn commit(&mut self) -> Result<()> {
        if self.open {
            self.open = false;
            if let Err(e) = self.db.execute_batch("COMMIT") {
                let _ = self.db.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        Ok(())
    }

    pub fn next_id(&self) -> Result<u64> {
        self.db.query_row("SELECT COALESCE(MAX(id), 0) + 1 FROM obs", [], |r| r.get::<_, i64>(0).map(|n| n as u64))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_obs(&mut self, id: u64, ts: i64, kind: u8, hops: u8, path: &Path, rssi: i8, snr4: i8, len: usize) -> Result<()> {
        self.write()?
            .prepare_cached(
                "INSERT INTO obs(id, ts, kind, width, hops, path, rssi, snr4, len)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?
            .execute(params![id as i64, ts, kind, path.0, hops, path.1, rssi, snr4, len as i64])?;
        Ok(())
    }

    /// Another copy arrived. `alt` is its route unless it was the first one.
    pub fn add_copy(&mut self, id: u64, alt: Option<&Path>) -> Result<()> {
        let db = self.write()?;
        db.prepare_cached("UPDATE obs SET copies = copies + 1 WHERE id = ?1")?.execute([id as i64])?;
        if let Some((width, path)) = alt {
            db.prepare_cached(
                "INSERT INTO alts(obs, width, path) SELECT ?1, ?2, ?3
                 WHERE EXISTS(SELECT 1 FROM obs WHERE id = ?1)
                 ON CONFLICT(obs, width, path) DO UPDATE SET copies = copies + 1",
            )?
            .execute(params![id as i64, width, path])?;
        }
        Ok(())
    }

    pub fn count(&mut self, ts: i64, kind: i64, flood: bool, n: i64) -> Result<()> {
        self.write()?
            .prepare_cached(
                "INSERT INTO traffic VALUES(?1, ?2, ?3, ?4)
                 ON CONFLICT(hour, kind, flood) DO UPDATE SET n = n + ?4",
            )?
            .execute(params![ts / 3600, kind, flood, n])?;
        Ok(())
    }

    pub fn add_sample(&mut self, s: &Sample) -> Result<()> {
        self.write()?
            .prepare_cached("INSERT OR REPLACE INTO samples VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)")?
            .execute(params![s.ts, s.uptime, s.noise, s.rx_air, s.tx_air, s.recv, s.errors])?;
        Ok(())
    }

    pub fn heard(&mut self, key: &[u8], kind: u8, label: &str, ts: i64) -> Result<()> {
        self.write()?
            .prepare_cached(
                "INSERT INTO nodes(pubkey, kind, label, first_seen, last_seen) VALUES(?1, ?2, ?3, ?4, ?4) ON CONFLICT(pubkey)
                 DO UPDATE SET kind = ?2, label = ?3, last_seen = MAX(last_seen, ?4)",
            )?
            .execute(params![key, kind, label, ts])?;
        Ok(())
    }

    pub fn place(&mut self, key: &[u8], place: Option<(i32, i32)>) -> Result<()> {
        let (lat, lon) = place.unzip();
        self.write()?
            .prepare_cached("UPDATE nodes SET lat = ?2, lon = ?3 WHERE pubkey = ?1")?
            .execute(params![key, lat, lon])?;
        Ok(())
    }

    // Reading

    pub fn observations(&self, since: i64, each: impl FnMut(Obs)) -> Result<()> {
        self.observations_between(since, i64::MAX, each)
    }

    pub fn observations_between(&self, from: i64, to: i64, mut each: impl FnMut(Obs)) -> Result<()> {
        let mut q = self
            .db
            .prepare_cached("SELECT width, hops, path, copies FROM obs WHERE ts >= ?1 AND ts < ?2")?;
        let mut rows = q.query([from, to])?;
        while let Some(r) = rows.next()? {
            each(Obs { width: r.get(0)?, hops: r.get(1)?, path: r.get(2)?, copies: r.get(3)? });
        }
        Ok(())
    }

    /// Alternate routes and how many packets used each.
    pub fn alternates(&self, since: i64) -> Result<Vec<(Path, i64)>> {
        self.db
            .prepare_cached(
                "SELECT a.width, a.path, COUNT(*) FROM alts a JOIN obs o ON o.id = a.obs
                 WHERE o.ts >= ?1 GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2",
            )?
            .query_map([since], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?
            .collect()
    }

    pub fn coverage(&self, since: i64, longest_step: i64) -> Result<Coverage> {
        self.coverage_between(since, i64::MAX, longest_step)
    }

    pub fn coverage_between(&self, from: i64, to: i64, longest_step: i64) -> Result<Coverage> {
        let mut q = self.db.prepare_cached(
            "SELECT ts, uptime, noise, rx_air FROM samples WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts",
        )?;
        let mut rows = q.query([from, to])?;
        let (mut out, mut last) = (Coverage::default(), None::<(i64, i64, i64)>);
        let (mut noise, mut n) = (0, 0);
        while let Some(r) = rows.next()? {
            let (ts, up, floor, air): (i64, i64, i64, i64) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            noise += floor;
            n += 1;
            if let Some((t0, up0, air0)) = last {
                let dt = ts - t0;
                // A long step is a gap; a smaller uptime or counter is a restart
                if dt <= longest_step && up >= up0 && air >= air0 {
                    out.secs += dt;
                    out.rx_air += air - air0;
                }
            }
            last = Some((ts, up, air));
        }
        out.noise = (n > 0).then(|| noise / n);
        Ok(out)
    }

    pub fn traffic(&self, since: i64) -> Result<Vec<(i64, bool, i64)>> {
        self.db
            .prepare_cached(
                "SELECT kind, flood, SUM(n) FROM traffic WHERE hour >= ?1 GROUP BY 1, 2 ORDER BY 3 DESC",
            )?
            .query_map([since / 3600], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect()
    }

    /// Every packet the radio reported in this hour, of any kind.
    pub fn packets_in(&self, hour: i64) -> Result<i64> {
        self.db.query_row(
            "SELECT COALESCE(SUM(n), 0) FROM traffic WHERE hour = ?1 AND kind >= 0",
            [hour],
            |r| r.get(0),
        )
    }

    pub fn last_obs(&self) -> Result<Option<i64>> {
        self.db.query_row("SELECT MAX(ts) FROM obs", [], |r| r.get(0))
    }

    /// Repeaters and room servers, most recently heard first.
    pub fn nodes(&self) -> Result<Vec<Node>> {
        self.db
            .prepare_cached("SELECT pubkey, kind, label, last_seen, lat, lon FROM nodes ORDER BY last_seen DESC")?
            .query_map([], |r| {
                let place = r.get::<_, Option<i32>>(4)?.zip(r.get(5)?);
                Ok(Node { key: r.get(0)?, kind: r.get(1)?, label: r.get(2)?, last_seen: r.get(3)?, place })
            })?
            .collect()
    }

    pub fn size(&self) -> Result<i64> {
        self.db.query_row(
            "SELECT (page_count - freelist_count) * page_size
             FROM pragma_page_count, pragma_freelist_count, pragma_page_size",
            [],
            |r| r.get(0),
        )
    }

    // Upkeep

    /// Summarise finished hours, so trends outlive the detailed records.
    pub fn roll_up(&mut self, now: i64) -> Result<()> {
        let done: Option<i64> =
            self.db.query_row("SELECT MAX(hour) FROM rollup", [], |r| r.get(0)).optional()?.flatten();
        let first: Option<i64> = self.db.query_row("SELECT MIN(ts) / 3600 FROM obs", [], |r| r.get(0))?;
        let Some(first) = first else { return Ok(()) };
        for hour in done.map_or(first, |h| h + 1)..now / 3600 {
            let mut sums = std::collections::BTreeMap::<(&str, String), i64>::new();
            let mut add = |m, item, n| *sums.entry((m, item)).or_default() += n;
            let mut q = self.db.prepare_cached(
                "SELECT width, hops, path, copies FROM obs WHERE ts >= ?1 AND ts < ?1 + 3600",
            )?;
            let mut rows = q.query([hour * 3600])?;
            while let Some(r) = rows.next()? {
                let (w, hops, path, copies): (u8, u8, Vec<u8>, i64) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                add("total", "unique".into(), 1);
                add("total", "copies".into(), copies);
                add("hops", hops.to_string(), 1);
                add("route", super::report::route(w, &path), 1);
                for id in super::report::distinct_ids(w, &path) {
                    add("hub", id, 1);
                }
            }
            drop(rows);
            drop(q);
            let db = self.write()?;
            // An empty hour still leaves a mark, so it isn't scanned again
            db.execute("INSERT OR REPLACE INTO rollup VALUES(?1, 'total', 'unique', 0)", [hour])?;
            for ((metric, item), n) in sums {
                db.prepare_cached("INSERT OR REPLACE INTO rollup VALUES(?1, ?2, ?3, ?4)")?
                    .execute(params![hour, metric, item, n])?;
            }
        }
        Ok(())
    }

    /// Delete old records, and the oldest ones if the file is over its limit.
    pub fn purge(&mut self, now: i64, obs_days: i64, rollup_days: i64, max_bytes: i64) -> Result<()> {
        let (old, older) = (now - obs_days * 86400, now - rollup_days * 86400);
        let db = self.write()?;
        db.execute("DELETE FROM obs WHERE ts < ?1", [old])?;
        db.execute("DELETE FROM samples WHERE ts < ?1", [old])?;
        db.execute("DELETE FROM traffic WHERE hour < ?1", [older / 3600])?;
        db.execute("DELETE FROM rollup WHERE hour < ?1", [older / 3600])?;
        db.execute("DELETE FROM nodes WHERE last_seen < ?1", [older])?;
        self.commit()?;
        while self.size()? > max_bytes {
            let n = self.db.execute(
                "DELETE FROM obs WHERE id IN (SELECT id FROM obs ORDER BY ts LIMIT
                 (SELECT COUNT(*) / 10 + 1 FROM obs))",
                [],
            )?;
            if n == 0 {
                break;
            }
        }
        // Reading the rows is what makes SQLite do the work
        self.db.prepare("PRAGMA incremental_vacuum")?.query([])?.next()?;
        Ok(())
    }

    /// Hourly totals for export: hour, metric, item, count.
    pub fn rollups(&self, since: i64) -> Result<Vec<(i64, String, String, i64)>> {
        self.db
            .prepare("SELECT hour, metric, item, n FROM rollup WHERE hour >= ?1 AND n > 0")?
            .query_map([since / 3600], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64, uptime: i64, rx_air: i64) -> Sample {
        Sample { ts, uptime, rx_air, noise: -117, ..Default::default() }
    }

    #[test]
    fn coverage_ignores_gaps_and_restarts() {
        let mut s = MeshStore::open_memory().unwrap();
        for x in [
            sample(0, 1000, 10),
            sample(60, 1060, 13),
            // Unplugged for ten minutes
            sample(660, 1660, 90),
            sample(720, 1720, 92),
            // Radio restarted
            sample(780, 5, 0),
            sample(840, 65, 1),
        ] {
            s.add_sample(&x).unwrap();
        }
        let c = s.coverage(0, 150).unwrap();
        assert_eq!((c.secs, c.rx_air, c.noise), (180, 6, Some(-117)));
        assert_eq!(s.coverage(9999, 150).unwrap(), Coverage::default());
    }

    #[test]
    fn retention_rollups_and_size_limit() {
        let mut s = MeshStore::open_memory().unwrap();
        let day = 86400;
        for i in 0..2000u64 {
            let ts = i as i64 * day / 200;
            s.add_obs(i + 1, ts, 5, 1, &(1, vec![0xA3]), -90, 20, 40).unwrap();
        }
        s.roll_up(10 * day).unwrap();
        s.purge(10 * day, 7, 30, i64::MAX).unwrap();
        let mut n = 0;
        s.observations(0, |_| n += 1).unwrap();
        assert_eq!(n, 1400);
        let unique: i64 =
            s.rollups(0).unwrap().iter().filter(|r| r.1 == "total" && r.2 == "unique").map(|r| r.3).sum();
        assert_eq!(unique, 2000);
        s.purge(10 * day, 7, 30, 1).unwrap();
        assert_eq!(s.last_obs().unwrap(), None);
    }
}
