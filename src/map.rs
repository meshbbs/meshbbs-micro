//! What this radio hears of the mesh, for the public map, if the owner joined
//! with `minibbs map`: which links and repeaters carried traffic, hour by hour.
//! Never messages, people or their positions.
//!
//! `curl` does the talking, so this program needs no encryption code.

use crate::config::Config;
use crate::mesh::report::{distinct_ids, resolve};
use crate::mesh::store::{MeshStore, Node};
use crate::proto::companion::hex;
use crate::service::unix_now;
use crate::store::Store;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::Duration;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// One record in the database, so that it is always saved as a whole.
const RECORD: &str = "map";
/// After a longer time offline, only the latest hours are sent.
const MOST_HOURS: i64 = 24;
const MOST_LINKS: usize = 200;
/// Seconds until the board has written down what it heard in an hour.
const WRITTEN: i64 = 90;
/// The website forgets a board by itself 31 days after its last report.
const FORGOTTEN: i64 = 35 * 24;

pub const HOW: &str = "sudo minibbs map \"Mill Hill\" \"Kraków\"";

/// A board on the map. The website is the one it joined, whatever the settings
/// say later.
struct Member {
    name: String,
    /// Town or region. Boards with the same one are shown together.
    area: String,
    url: String,
    /// Random. It is how the website knows it is the same board again, so it is
    /// a secret between the two.
    id: String,
    /// The last hour that the website has. 0 if it has nothing.
    done: i64,
    /// Whether it has this name and area too.
    known: bool,
}

/// What a website still has to delete.
struct Left {
    hour: i64,
    url: String,
    id: String,
}

#[derive(Default)]
struct State {
    on: Option<Member>,
    left: Vec<Left>,
}

impl State {
    fn load(bbs: &Store) -> Res<State> {
        let mut s = State::default();
        for line in bbs.meta(RECORD)?.unwrap_or_default().lines() {
            match line.split('\t').collect::<Vec<_>>()[..] {
                ["on", name, area, url, id, done, known] => {
                    s.on = Some(Member { name: name.into(), area: area.into(), url: url.into(), id: id.into(), done: done.parse()?, known: known == "1" });
                }
                ["left", hour, url, id] => s.left.push(Left { hour: hour.parse()?, url: url.into(), id: id.into() }),
                _ => return Err("the board's own note about the map can't be read".into()),
            }
        }
        Ok(s)
    }

    /// No name, address or id has a tab or a line break in it.
    fn save(&self, bbs: &Store) -> Res<()> {
        let mut text = String::new();
        if let Some(m) = &self.on {
            writeln!(text, "on\t{}\t{}\t{}\t{}\t{}\t{}", m.name, m.area, m.url, m.id, m.done, m.known as u8)?;
        }
        for l in &self.left {
            writeln!(text, "left\t{}\t{}\t{}", l.hour, l.url, l.id)?;
        }
        Ok(bbs.set_meta(RECORD, &text)?)
    }

    /// From now on nothing is sent there, except that it has to be deleted.
    fn leave(&mut self) {
        if let Some(m) = self.on.take() {
            self.left.push(Left { hour: unix_now() / 3600, url: m.url, id: m.id });
        }
    }

    /// For whoever joins again, or asks.
    fn still(&self) -> String {
        self.left.iter().map(|l| format!("\nWhat it sent before still has to be deleted: {}. The board tries every hour.", page(&l.url))).collect()
    }

    /// Asks the websites it has left to delete everything, until they have.
    fn goodbye(&mut self, bbs: &Store) -> Res<()> {
        let mut trouble = Ok(());
        for l in std::mem::take(&mut self.left) {
            if let Err(e) = send(&l.url, &format!("{}\ndelete\n.\n", head(&l.id))) {
                if unix_now() / 3600 - l.hour < FORGOTTEN {
                    self.left.push(l);
                    trouble = Err(e);
                }
            }
        }
        self.save(bbs)?;
        trouble
    }

    /// Sends every full hour that the website doesn't have yet.
    fn hello(&mut self, cfg: &Config, bbs: &Store) -> Res<()> {
        let Some(m) = self.on.as_mut().filter(|_| cfg.mesh.enabled) else {
            return Ok(());
        };
        let this = whole_hours(unix_now());
        send(&m.url, &report(cfg, &m.id, m, m.done + 1, this)?)?;
        (m.done, m.known) = (this - 1, true);
        self.save(bbs)
    }
}

/// Up to here, hours are over and written down.
fn whole_hours(now: i64) -> i64 {
    (now - WRITTEN) / 3600
}

/// Where people see it.
fn page(url: &str) -> String {
    format!("{}/map", url.trim_end_matches("/api/report"))
}

/// The command and the running board take turns, so that nothing arrives at the
/// website after the board has left.
fn alone(cfg: &Config) -> Res<File> {
    let f = File::create(cfg.bbs.data_dir.join("map.lock"))?;
    while unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e.into());
        }
    }
    Ok(f)
}

/// Sends a few minutes past every hour, from a thread that sleeps until then.
/// Also if the board isn't on the map, because it can join at any time.
pub fn start(cfg: &Config) {
    let cfg = cfg.clone();
    let run = move || {
        // Not every board at the same moment
        let late = 120 + i64::from(crate::auth::random::<1>()[0]) * 2;
        let mut last = Ok(String::new());
        loop {
            let wait = 3600 - (unix_now() - late).rem_euclid(3600);
            std::thread::sleep(Duration::from_secs(wait as u64));
            let now = every_hour(&cfg).map_err(|e| e.to_string());
            if last != now {
                match &now {
                    Ok(said) if said.is_empty() => {}
                    Ok(said) => crate::log!("{said}"),
                    Err(e) => crate::log!("the public map, trying every hour: {e}"),
                }
                last = now;
            }
        }
    };
    std::thread::Builder::new()
        .name("map".into())
        .stack_size(256 * 1024)
        .spawn(run)
        .expect("the system can start a thread");
}

/// Returns what is true now, or nothing if there was nothing to do.
fn every_hour(cfg: &Config) -> Res<String> {
    let _turn = alone(cfg)?;
    let bbs = Store::open(&cfg.db_path())?;
    let mut s = State::load(&bbs)?;
    let leaving = !s.left.is_empty();
    let gone = s.goodbye(&bbs);
    s.hello(cfg, &bbs).map_err(|e| format!("can't send: {e}"))?;
    gone.map_err(|e| format!("can't delete what it had before: {e}"))?;
    Ok(match &s.on {
        Some(m) if cfg.mesh.enabled => format!("on the public map as {}", m.name),
        _ if leaving => "deleted from the public map".into(),
        _ => String::new(),
    })
}

/// `minibbs map <name> <area>`, also to change them.
pub fn join(cfg: &Config, name: &str, area: &str) -> Res<String> {
    let fine = |s: &str, most| {
        (2..=most).contains(&s.chars().count())
            && s.trim() == s
            && s.chars().all(|c| c.is_alphanumeric() || " .,'-_".contains(c))
    };
    if !fine(name, 24) || !fine(area, 40) {
        return Err("the name needs 2 to 24 letters or digits, and the town 2 to 40. Spaces and . , ' - _ are fine too".into());
    }
    if !cfg.mesh.enabled {
        return Err("the board doesn't count what its radio hears. Set enabled = true under [mesh] in the settings, and restart it".into());
    }
    let _turn = alone(cfg)?;
    let bbs = Store::open(&cfg.db_path())?;
    let mut s = State::load(&bbs)?;
    // The settings have another website now
    if s.on.as_ref().is_some_and(|m| m.url != cfg.map.url) {
        s.leave();
    }
    let new = || Member { name: String::new(), area: String::new(), url: cfg.map.url.clone(), id: hex(&crate::auth::random::<16>()), done: 0, known: false };
    let m = s.on.get_or_insert_with(new);
    (m.name, m.area, m.known) = (name.into(), area.into(), false);
    let there = m.done > 0;
    s.save(&bbs)?;
    // If that fails, it has time
    let _ = s.goodbye(&bbs);
    let page = page(&cfg.map.url);
    let said = match s.hello(cfg, &bbs) {
        Ok(()) if there => format!("On the map it's called {name}, {area} now: {page}"),
        Ok(()) => format!("{name} joins the map. It shows up after about three hours: {page}"),
        Err(e) => format!("{name} joins the map, but the website can't be reached now: {e}.\nThe board tries again every hour."),
    };
    Ok(said + &s.still())
}

/// `minibbs map off`. From now on nothing is sent, also if the website can't be
/// reached to delete what it has.
pub fn leave(cfg: &Config) -> Res<String> {
    let _turn = alone(cfg)?;
    let bbs = Store::open(&cfg.db_path())?;
    let mut s = State::load(&bbs)?;
    s.leave();
    if s.left.is_empty() {
        return Ok("It isn't on the map.".into());
    }
    s.save(&bbs)?;
    Ok(match s.goodbye(&bbs) {
        Ok(()) => "Off the map. Everything from this board is deleted there.".into(),
        Err(e) => format!("Nothing is sent any more, but what the map has couldn't be deleted yet: {e}.\nThe board tries again every hour."),
    })
}

/// `minibbs map`: whether it's on the map, and exactly what it sends. Changes
/// nothing.
pub fn status(cfg: &Config) -> Res<String> {
    let s = State::load(&Store::open(&cfg.db_path())?)?;
    let Some(m) = &s.on else {
        return Ok(if s.left.is_empty() {
            format!("Not on the map. To join, with a name for the board and its town:\n  {HOW}")
        } else {
            format!("Off the map.{}", s.still())
        });
    };
    let hour = whole_hours(unix_now());
    let silent = hour - 1 - m.done;
    let state = if !cfg.mesh.enabled {
        "sends nothing to the map any more after its next restart, because the settings have enabled = false under [mesh]"
    } else if m.done > 0 && silent > 24 {
        "has sent nothing to the map for more than a day. The board tries every hour, and after a month it's off the map"
    } else if m.known {
        "is on the map"
    } else if m.done == 0 {
        "joins the map when the website can be reached. The board tries every hour"
    } else {
        "is the new name on the map when the website can be reached. The board tries every hour"
    };
    // People show this to others, so the secret stays out of it
    let report = report(cfg, "(only this board and the website know it)", m, hour - 1, hour).unwrap_or_else(|e| format!("It can't be read now: {e}"));
    Ok(format!(
        "{}, {} {state}: {}{}\nTo leave it and delete everything there: sudo minibbs map off\n\nAbout the last hour, it would send this now:\n\n{}",
        m.name, m.area, page(&m.url), s.still(), report.trim_end()
    ))
}

/// Exactly what is sent about the hours from `from` until `to`.
fn report(cfg: &Config, id: &str, m: &Member, from: i64, to: i64) -> Res<String> {
    let mesh = MeshStore::read(&cfg.mesh_db_path())?;
    let nodes = mesh.nodes()?;
    let mut hours = String::new();
    let mut named = BTreeSet::new();
    for h in from.max(to - MOST_HOURS)..to {
        hour(cfg, &mesh, &nodes, h, &mut hours, &mut named)?;
    }
    let mut out = format!("{}\nname {}\narea {}\n", head(id), m.name, m.area);
    for n in nodes.iter().filter(|n| named.contains(&n.key[..8])) {
        let place = n.place.map_or("- -".into(), |(lat, lon)| format!("{:.5} {:.5}", lat as f64 / 1e6, lon as f64 / 1e6));
        writeln!(out, "repeater {} {place} {}", hex(&n.key[..8]), crate::text::one_line(&n.label))?;
    }
    Ok(out + &hours + ".\n")
}

/// One hour. A repeater is named only if its short ID can't mean another one.
fn hour(cfg: &Config, mesh: &MeshStore, nodes: &[Node], h: i64, out: &mut String, named: &mut BTreeSet<Vec<u8>>) -> Res<()> {
    let (from, to) = (h * 3600, (h + 1) * 3600);
    let cover = mesh.coverage_between(from, to, cfg.mesh.sample_secs as i64 * 5 / 2)?;
    let key = |id: &str| resolve(nodes, id).filter(|n| n.kind == 2).map(|n| n.key[..8].to_vec());
    let mut heard = BTreeMap::<Vec<u8>, i64>::new();
    let mut links = BTreeMap::<(Vec<u8>, Vec<u8>), i64>::new();
    let (mut unique, mut hops) = (0, [0i64; 5]);
    mesh.observations_between(from, to, |o| {
        unique += 1;
        hops[o.hops.min(4) as usize] += 1;
        for k in distinct_ids(o.width, &o.path).iter().filter_map(|i| key(i)) {
            *heard.entry(k).or_default() += 1;
        }
        let path: Vec<_> = o.path.chunks(o.width.max(1) as usize).map(|c| key(&hex(c))).collect();
        let pairs: BTreeSet<_> = path.windows(2).filter_map(|p| p[0].clone().zip(p[1].clone())).filter(|(a, b)| a != b).collect();
        for p in pairs {
            *links.entry(p).or_default() += 1;
        }
    })?;
    // Its own advert counts as a sign of life too
    for n in nodes.iter().filter(|n| n.kind == 2 && (from..to).contains(&n.last_seen)) {
        heard.entry(n.key[..8].to_vec()).or_default();
    }
    let air = if cover.secs > 0 { cover.rx_air as f64 * 100.0 / cover.secs as f64 } else { 0.0 };
    writeln!(
        out, "hour {h} {} {} {unique} {} {} {air:.1}",
        (cover.secs / 60).min(60), mesh.packets_in(h)?, hops.map(|n| n.to_string()).join("/"), cover.noise.unwrap_or(0)
    )?;
    for (k, n) in &heard {
        writeln!(out, "heard {} {n}", hex(k))?;
    }
    let mut links: Vec<_> = links.into_iter().collect();
    links.sort_by_key(|(_, n)| -n);
    for ((a, b), n) in links.iter().take(MOST_LINKS) {
        writeln!(out, "link {} {} {n}", hex(a), hex(b))?;
    }
    named.extend(heard.into_keys());
    Ok(())
}

fn head(id: &str) -> String {
    format!("MiniBBS {}\nid {id}", env!("CARGO_PKG_VERSION"))
}

fn send(url: &str, text: &str) -> Res<()> {
    let mut curl = Command::new("curl")
        .args(["-q", "--silent", "--show-error", "--fail", "--max-time", "60", "--proto", "=http,https"])
        .args(["--user-agent", "", "--header", "Content-Type: text/plain", "--data-binary", "@-", "--url", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("can't start curl: {e}"))?;
    // If curl stops early, its own message says why
    let _ = curl.stdin.take().expect("it was piped").write_all(text.as_bytes());
    let out = curl.wait_with_output()?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("curl failed").into());
    }
    // A hotel's login page would also count as a success
    if out.stdout != b"OK\n" {
        return Err("something other than the website answered".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::store::Sample;
    use crate::store::Level;
    use std::io::Read;
    use std::net::TcpListener;

    const NOW: i64 = 1_800_000_000;
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nOK\n";
    const NOWHERE: &str = "http://127.0.0.1:1/api/report";

    fn board(test: &str) -> Config {
        let mut cfg = Config::default();
        cfg.bbs.data_dir = std::env::temp_dir().join(format!("meshbbs-map-{test}-{}", std::process::id()));
        cfg.map.url = NOWHERE.into();
        crate::service::prepare(&cfg).unwrap();
        cfg
    }

    /// A website that gives one answer. Returns its address and what it heard.
    fn site(answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/report", l.local_addr().unwrap());
        let heard = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let (mut all, mut buf) = (Vec::new(), [0; 1024]);
            while !all.ends_with(b"\n.\n") {
                let n = s.read(&mut buf).unwrap();
                assert!(n > 0);
                all.extend(&buf[..n]);
            }
            s.write_all(answer.as_bytes()).unwrap();
            String::from_utf8(all).unwrap()
        });
        (url, heard)
    }

    /// The website has another address now. Only in tests.
    fn moved(cfg: &mut Config, url: &str) {
        let bbs = Store::open(&cfg.db_path()).unwrap();
        let mut s = State::load(&bbs).unwrap();
        s.on.iter_mut().for_each(|m| m.url = url.into());
        s.left.iter_mut().for_each(|l| l.url = url.into());
        s.save(&bbs).unwrap();
        cfg.map.url = url.into();
    }

    fn state(cfg: &Config) -> State {
        State::load(&Store::open(&cfg.db_path()).unwrap()).unwrap()
    }

    fn secret(cfg: &Config) -> String {
        state(cfg).on.unwrap().id
    }

    #[test]
    fn a_report_has_links_and_repeaters_and_nobody_else() {
        let cfg = board("report");
        let mut m = MeshStore::open(&cfg.mesh_db_path()).unwrap();
        let h = NOW / 3600;
        for i in 0..=30 {
            m.add_sample(&Sample { ts: h * 3600 + i * 60, uptime: 1000 + i * 60, rx_air: i, noise: -117, ..Default::default() }).unwrap();
        }
        m.count(h * 3600 + 5, 4, true, 900).unwrap();
        m.count(h * 3600 + 5, crate::mesh::store::MALFORMED, false, 7).unwrap();
        // Two repeaters with their own first byte, two that share one, and a room server
        let nodes: [(&[u8], u8); 5] = [(&[0xA3], 2), (&[0x2F], 2), (&[0x11, 1], 2), (&[0x11, 2], 2), (&[0x77], 3)];
        for (i, (start, kind)) in nodes.iter().enumerate() {
            let mut key = [9; 32];
            key[..start.len()].copy_from_slice(start);
            m.heard(&key, *kind, &format!("node {i}\nhour 1"), h * 3600 + 10 - i as i64 * 7200).unwrap();
            m.place(&key, (i == 0).then_some((50_061_430, -19_937_000))).unwrap();
        }
        let paths: [(&[u8], u64); 5] = [(&[0xA3, 0x2F], 3), (&[0xA3, 0x11, 0x2F], 2), (&[0x2F, 0xA3, 0x2F], 1), (&[], 4), (&[0x77, 0x2F], 1)];
        let mut id = 1;
        for (path, n) in paths {
            for _ in 0..n {
                m.add_obs(id, h * 3600 + 60, 5, path.len() as u8, &(1, path.to_vec()), -90, 20, 40).unwrap();
                id += 1;
            }
        }
        m.commit().unwrap();
        Store::open(&cfg.db_path()).unwrap().create_user("alice", Level::User, NOW).unwrap();
        let e = Member { name: "Mill Hill".into(), area: "Łódź, Poland".into(), url: String::new(), id: String::new(), done: 0, known: false };
        let r = report(&cfg, "5ec2e7", &e, h, h + 1).unwrap();
        let (head, rest) = r.split_once("\nname ").unwrap();
        assert_eq!(head, concat!("MiniBBS ", env!("CARGO_PKG_VERSION"), "\nid 5ec2e7"));
        let expected = format!(
            "Mill Hill\narea Łódź, Poland\n\
             repeater a309090909090909 50.06143 -19.93700 node 0 hour 1\n\
             repeater 2f09090909090909 - - node 1 hour 1\n\
             hour {h} 30 900 11 4/0/4/3/0 -117 1.7\n\
             heard 2f09090909090909 7\nheard a309090909090909 6\n\
             link a309090909090909 2f09090909090909 4\nlink 2f09090909090909 a309090909090909 1\n.\n"
        );
        assert_eq!(rest, expected);
        assert_eq!(report(&cfg, "5ec2e7", &e, 0, h + 1).unwrap().matches("\nhour ").count(), MOST_HOURS as usize);
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn joining_and_leaving_are_one_command_each() {
        let mut cfg = board("join");
        // Not there, so nothing is sent, and there is nothing to leave
        assert_eq!(every_hour(&cfg).unwrap(), "");
        assert!(status(&cfg).unwrap().contains(HOW));
        assert_eq!(leave(&cfg).unwrap(), "It isn't on the map.");

        let (url, heard) = site(OK);
        cfg.map.url = url.clone();
        let said = join(&cfg, "Mill Hill", "Kraków, Poland").unwrap();
        assert!(said.starts_with("Mill Hill joins the map. ") && said.ends_with(&url.replace("/api/report", "/map")), "{said}");
        let sent = heard.join().unwrap();
        assert!(sent.starts_with("POST /api/report") && !sent.to_lowercase().contains("user-agent"), "{sent}");
        assert!(sent.contains("\nname Mill Hill\narea Kraków, Poland\n"), "{sent}");
        let id = secret(&cfg);
        assert!(id.len() == 32 && sent.contains(&format!("\nid {id}\n")));

        // Whoever asks sees all of it except the secret
        let said = status(&cfg).unwrap();
        assert!(said.contains("Mill Hill, Kraków, Poland is on the map") && said.contains("\nname Mill Hill\n") && !said.contains(&id), "{said}");

        // Another name is the same board
        let (url, heard) = site(OK);
        moved(&mut cfg, &url);
        assert!(join(&cfg, "Mill Hill 2", "Kraków").unwrap().starts_with("On the map it's called Mill Hill 2, Kraków now"));
        assert!(status(&cfg).unwrap().starts_with("Mill Hill 2, Kraków is on the map"));
        assert!(heard.join().unwrap().contains(&format!("id {id}\nname Mill Hill 2\narea Kraków\n")));

        let (url, heard) = site(OK);
        moved(&mut cfg, &url);
        cfg.map.url = NOWHERE.into();
        assert!(!status(&cfg).unwrap().contains(&page(NOWHERE)), "it is where it joined, whatever the settings say now");
        assert!(leave(&cfg).unwrap().starts_with("Off the map."));
        assert!(heard.join().unwrap().ends_with(&format!("id {id}\ndelete\n.\n")));
        assert_eq!(every_hour(&cfg).unwrap(), "", "and nothing is sent any more");
        assert!(status(&cfg).unwrap().starts_with("Not on the map."));
        join(&cfg, "Mill Hill", "Kraków").unwrap();
        assert_ne!(secret(&cfg), id, "next time it is a new board");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn without_internet_it_joins_and_leaves_later() {
        let mut cfg = board("offline");
        assert!(join(&cfg, "Mill Hill", "Kraków").unwrap().contains("tries again every hour"));
        let id = secret(&cfg);
        assert!(status(&cfg).unwrap().starts_with("Mill Hill, Kraków joins the map when"), "nothing has arrived yet");
        for (answer, why) in [
            // A hotel's login page
            ("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>", "something other"),
            ("HTTP/1.1 503 Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "503"),
        ] {
            let (url, heard) = site(answer);
            moved(&mut cfg, &url);
            assert!(every_hour(&cfg).unwrap_err().to_string().contains(why), "{why}");
            assert!(heard.join().unwrap().contains(&format!("id {id}\nname Mill Hill\n")));
        }
        let (url, heard) = site(OK);
        moved(&mut cfg, &url);
        assert_eq!(every_hour(&cfg).unwrap(), "on the public map as Mill Hill");
        heard.join().unwrap();
        assert!(status(&cfg).unwrap().starts_with("Mill Hill, Kraków is on the map"));
        let quiet = Config { mesh: crate::config::Mesh { enabled: false, ..cfg.mesh.clone() }, ..cfg.clone() };
        assert!(status(&quiet).unwrap().starts_with("Mill Hill, Kraków sends nothing to the map any more after"));
        assert_eq!(every_hour(&quiet).unwrap(), "");

        // A day without internet
        let bbs = Store::open(&cfg.db_path()).unwrap();
        let mut s = state(&cfg);
        s.on.as_mut().unwrap().done -= 25;
        s.save(&bbs).unwrap();
        assert!(status(&cfg).unwrap().starts_with("Mill Hill, Kraków has sent nothing to the map for more than a day"));
        s.on.as_mut().unwrap().done += 25;
        s.save(&bbs).unwrap();

        // A new name that the website doesn't know yet
        moved(&mut cfg, NOWHERE);
        assert!(join(&cfg, "Hill", "Kraków").unwrap().contains("tries again every hour"));
        assert!(status(&cfg).unwrap().starts_with("Hill, Kraków is the new name on the map when"));

        // Leaving counts at once. Only the deleting has to wait
        assert!(leave(&cfg).unwrap().starts_with("Nothing is sent any more"));
        assert!(status(&cfg).unwrap().starts_with("Off the map."));
        assert!(every_hour(&cfg).is_err());
        assert!(leave(&cfg).unwrap().starts_with("Nothing is sent any more"), "still not deleted");
        let (url, heard) = site(OK);
        moved(&mut cfg, &url);
        assert_eq!(every_hour(&cfg).unwrap(), "deleted from the public map");
        let sent = heard.join().unwrap();
        assert!(sent.ends_with(&format!("id {id}\ndelete\n.\n")) && !sent.contains("name"), "{sent}");
        assert_eq!(every_hour(&cfg).unwrap(), "");
        assert!(status(&cfg).unwrap().starts_with("Not on the map."));
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn what_it_left_is_deleted_also_if_it_joins_again_first() {
        let mut cfg = board("again");
        join(&cfg, "Hill", "Town").unwrap();
        let old = secret(&cfg);
        leave(&cfg).unwrap();
        // The website that it left doesn't answer, and the new one does
        let (url, heard) = site(OK);
        cfg.map.url = url;
        let said = join(&cfg, "Hill", "Town").unwrap();
        let still = format!("\nWhat it sent before still has to be deleted: {}.", page(NOWHERE));
        assert!(said.starts_with("Hill joins the map.") && said.contains(&still), "{said}");
        assert!(status(&cfg).unwrap().contains(&still));
        assert!(heard.join().unwrap().contains("\nname Hill\n"));
        let s = state(&cfg);
        assert_eq!((s.left.len(), s.left[0].id.as_str(), s.left[0].url.as_str()), (1, old.as_str(), NOWHERE));
        // Another website in the settings is the same as leaving and joining
        let first = secret(&cfg);
        cfg.map.url = "http://127.0.0.1:2/api/report".into();
        join(&cfg, "Hill", "Town").unwrap();
        let s = state(&cfg);
        assert_eq!(s.left.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), [&old, &first]);
        assert_ne!(s.on.unwrap().id, first);
        // After a month the website has forgotten it by itself
        let bbs = Store::open(&cfg.db_path()).unwrap();
        let mut s = state(&cfg);
        s.left[0].hour -= FORGOTTEN;
        assert!(s.goodbye(&bbs).is_err());
        assert_eq!(state(&cfg).left.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), [&first]);
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn an_hour_counts_when_it_is_written_down() {
        let h = NOW / 3600;
        assert_eq!([0, 89, 90, 3599].map(|s| whole_hours(h * 3600 + s) - h), [-1, -1, 0, 0]);
        assert!(Duration::from_secs(WRITTEN as u64) > 2 * crate::mesh::COMMIT_EVERY);
        let cfg = board("hours");
        let (url, heard) = site(OK);
        join(&Config { map: crate::config::Map { url }, ..cfg.clone() }, "Hill", "Town").unwrap();
        let sent = heard.join().unwrap();
        let last = sent.lines().rfind(|l| l.starts_with("hour ")).unwrap().split(' ').nth(1).unwrap().parse::<i64>().unwrap();
        assert_eq!(state(&cfg).on.unwrap().done, last, "the next report begins after the last hour of this one");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn it_can_be_read_while_the_board_collects() {
        let cfg = board("busy");
        join(&cfg, "Hill", "Town").unwrap();
        let mut m = MeshStore::open(&cfg.mesh_db_path()).unwrap();
        m.heard(&[9; 32], 2, "Kopiec", NOW).unwrap();
        m.commit().unwrap();
        // Not committed, so the database is locked for everybody who wants to write
        m.heard(&[8; 32], 2, "Wieża", NOW).unwrap();
        let start = std::time::Instant::now();
        let said = status(&cfg).unwrap();
        assert!(said.contains("\nname Hill\n") && said.contains("\nhour "), "{said}");
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(MeshStore::read(&cfg.mesh_db_path()).unwrap().nodes().unwrap().len(), 1);
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn names_that_the_website_would_refuse_never_get_that_far() {
        let mut cfg = board("names");
        for (name, area) in [("Hill", ""), ("", "Town"), ("H", "Town"), ("<b>x", "Town"), ("Hill", "a\nb"), (" Hill", "Town"), ("Hill", "Town "), ("x".repeat(25).as_str(), "Town"), ("Hill", "x".repeat(41).as_str())] {
            assert!(join(&cfg, name, area).is_err(), "{name} {area}");
        }
        cfg.mesh.enabled = false;
        assert!(join(&cfg, "Hill", "Town").unwrap_err().to_string().contains("[mesh]"));
        assert!(status(&cfg).unwrap().starts_with("Not on the map."));
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn a_report_on_its_way_arrives_before_the_goodbye() {
        let mut cfg = board("turns");
        let (url, heard) = site(OK);
        cfg.map.url = url;
        join(&cfg, "Hill", "Town").unwrap();
        heard.join().unwrap();
        // The board is sending, slowly, when somebody leaves
        let turn = alone(&cfg).unwrap();
        let (url, heard) = site(OK);
        moved(&mut cfg, &url);
        let other = cfg.clone();
        let leaving = std::thread::spawn(move || leave(&other).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!leaving.is_finished() && !heard.is_finished());
        drop(turn);
        assert!(leaving.join().unwrap().starts_with("Off the map."));
        assert!(heard.join().unwrap().ends_with("delete\n.\n"));
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }
}
