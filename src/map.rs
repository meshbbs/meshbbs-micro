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

/// Name and area, one line each. Empty while the board isn't on the map.
const ENTRY: &str = "map";
/// The entry that the website has. Empty until something has arrived there.
const SENT: &str = "map_sent";
/// The website it joined, whatever the settings say later.
const URL: &str = "map_url";
/// Also there while the website still has something to delete.
const ID: &str = "map_id";
/// The last hour the website has.
const DONE: &str = "map_hour";
/// After a longer time offline, only the latest hours are sent.
const MOST_HOURS: i64 = 24;
const MOST_LINKS: usize = 200;

pub const HOW: &str = "sudo minibbs map \"Mill Hill\" \"Kraków\"";

/// How the board is called on the map, and its town or region. Boards with the
/// same one are shown together.
struct Entry {
    name: String,
    area: String,
}

fn text(bbs: &Store, key: &str) -> Res<String> {
    Ok(bbs.meta(key)?.unwrap_or_default())
}

fn entry(bbs: &Store) -> Res<Option<Entry>> {
    let text = text(bbs, ENTRY)?;
    Ok(text.split_once('\n').map(|(name, area)| Entry { name: name.into(), area: area.into() }))
}

fn id(bbs: &Store) -> Res<Option<String>> {
    Ok(bbs.meta(ID)?.filter(|i| !i.is_empty()))
}

/// Next time it is a new board.
fn forget(bbs: &Store) -> Res<()> {
    for key in [ENTRY, SENT, URL, ID, DONE] {
        bbs.set_meta(key, "")?;
    }
    Ok(())
}

fn url(cfg: &Config, bbs: &Store) -> Res<String> {
    Ok(bbs.meta(URL)?.filter(|u| !u.is_empty()).unwrap_or_else(|| cfg.map.url.clone()))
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
                    Err(e) => crate::log!("can't reach the public map, trying every hour: {e}"),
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

fn every_hour(cfg: &Config) -> Res<String> {
    let _turn = alone(cfg)?;
    send_all(cfg, &Store::open(&cfg.db_path())?)
}

/// Sends every full hour the website doesn't have yet, or asks once more to be
/// deleted there. Returns what is true now, or nothing if there was nothing to do.
fn send_all(cfg: &Config, bbs: &Store) -> Res<String> {
    let url = url(cfg, bbs)?;
    match entry(bbs)? {
        Some(e) if cfg.mesh.enabled => {
            let this = unix_now() / 3600;
            let done = bbs.meta(DONE)?.and_then(|h| h.parse().ok()).unwrap_or(0);
            send(&url, &report(cfg, &known(bbs)?, &e, done + 1, this)?)?;
            bbs.set_meta(DONE, &(this - 1).to_string())?;
            bbs.set_meta(SENT, &format!("{}\n{}", e.name, e.area))?;
            Ok(format!("on the public map as {}", e.name))
        }
        None if id(bbs)?.is_some() => {
            send(&url, &format!("{}\ndelete\n.\n", head(&known(bbs)?)))?;
            forget(bbs)?;
            Ok("deleted from the public map".into())
        }
        _ => Ok(String::new()),
    }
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
    if entry(&bbs)?.is_none() {
        // What it promised when it left comes first, unless that website is gone
        // and the settings have another one
        if let (Err(e), true) = (send_all(cfg, &bbs), url(cfg, &bbs)? == cfg.map.url) {
            return Err(format!("what the map had before has to be deleted first, and the website can't be reached now: {e}").into());
        }
        forget(&bbs)?;
        bbs.set_meta(URL, &cfg.map.url)?;
    } else if url(cfg, &bbs)? != cfg.map.url {
        return Err(format!("it's on the map at {}. Leave that first: sudo minibbs map off", page(&url(cfg, &bbs)?)).into());
    }
    bbs.set_meta(ENTRY, &format!("{name}\n{area}"))?;
    let there = !text(&bbs, SENT)?.is_empty();
    Ok(match send_all(cfg, &bbs) {
        Ok(_) if there => format!("On the map it's called {name}, {area} now: {}", page(&cfg.map.url)),
        Ok(_) => format!("{name} joins the map. It shows up after about three hours: {}", page(&cfg.map.url)),
        Err(e) => format!("{name} joins the map, but the website can't be reached now: {e}.\nThe board tries again every hour."),
    })
}

/// `minibbs map off`. From now on nothing is sent, also if the website can't be
/// reached to delete what it has.
pub fn leave(cfg: &Config) -> Res<String> {
    let _turn = alone(cfg)?;
    let bbs = Store::open(&cfg.db_path())?;
    if entry(&bbs)?.is_none() && id(&bbs)?.is_none() {
        return Ok("It isn't on the map.".into());
    }
    bbs.set_meta(ENTRY, "")?;
    Ok(match send_all(cfg, &bbs) {
        Ok(_) => "Off the map. Everything from this board is deleted there.".into(),
        // An answer can get lost. But a single report shows nowhere, and the
        // website forgets it
        Err(_) if text(&bbs, SENT)?.is_empty() => {
            forget(&bbs)?;
            "Off the map. Nothing had arrived there yet.".into()
        }
        Err(e) => format!("Nothing is sent any more, but what the map has couldn't be deleted yet: {e}.\nThe board tries again every hour."),
    })
}

/// `minibbs map`: whether it's on the map, and exactly what was sent about the
/// last hour. Changes nothing.
pub fn status(cfg: &Config) -> Res<String> {
    let bbs = Store::open(&cfg.db_path())?;
    let Some(e) = entry(&bbs)? else {
        return Ok(match id(&bbs)? {
            Some(_) => "Off the map. What is still there gets deleted when the website can be reached.".into(),
            None => format!("Not on the map. To join, with a name for the board and its town:\n  {HOW}"),
        });
    };
    let page = page(&url(cfg, &bbs)?);
    let state = if !cfg.mesh.enabled {
        "sends nothing to the map, because the board doesn't count what its radio hears: enabled = false under [mesh] in the settings"
    } else if text(&bbs, SENT)? == text(&bbs, ENTRY)? {
        "is on the map"
    } else if text(&bbs, SENT)?.is_empty() {
        "joins the map when the website can be reached. The board tries every hour"
    } else {
        "is the new name on the map when the website can be reached. The board tries every hour"
    };
    let hour = unix_now() / 3600;
    // People show this to others, so the secret stays out of it
    let report = report(cfg, "(only this board and the website know it)", &e, hour - 1, hour).unwrap_or_else(|e| format!("It can't be read now: {e}"));
    Ok(format!(
        "{}, {} {state}: {page}\nTo leave it and delete everything there: sudo minibbs map off\n\nThis is what it sends about the last hour:\n\n{}",
        e.name, e.area, report.trim_end()
    ))
}

/// Exactly what is sent about the hours from `from` until `to`.
fn report(cfg: &Config, id: &str, entry: &Entry, from: i64, to: i64) -> Res<String> {
    let mesh = MeshStore::read(&cfg.mesh_db_path())?;
    let nodes = mesh.nodes()?;
    let mut hours = String::new();
    let mut named = BTreeSet::new();
    for h in from.max(to - MOST_HOURS)..to {
        hour(cfg, &mesh, &nodes, h, &mut hours, &mut named)?;
    }
    let mut out = format!("{}\nname {}\narea {}\n", head(id), entry.name, entry.area);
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

/// The id is random. It is how the website knows it is the same board again,
/// so it is a secret between the two.
fn known(bbs: &Store) -> Res<String> {
    if let Some(i) = id(bbs)? {
        return Ok(i);
    }
    let i = hex(&crate::auth::random::<16>());
    bbs.set_meta(ID, &i)?;
    Ok(i)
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
    fn moved(cfg: &Config) {
        Store::open(&cfg.db_path()).unwrap().set_meta(URL, &cfg.map.url).unwrap();
    }

    fn secret(cfg: &Config) -> Option<String> {
        id(&Store::open(&cfg.db_path()).unwrap()).unwrap()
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
        let e = Entry { name: "Mill Hill".into(), area: "Łódź, Poland".into() };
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
        assert_eq!(secret(&cfg), None);

        let (url, heard) = site(OK);
        cfg.map.url = url.clone();
        let said = join(&cfg, "Mill Hill", "Kraków, Poland").unwrap();
        assert!(said.starts_with("Mill Hill joins the map. ") && said.ends_with(&url.replace("/api/report", "/map")), "{said}");
        let sent = heard.join().unwrap();
        assert!(sent.starts_with("POST /api/report") && !sent.to_lowercase().contains("user-agent"), "{sent}");
        assert!(sent.contains("\nname Mill Hill\narea Kraków, Poland\n"), "{sent}");
        let id = secret(&cfg).unwrap();
        assert!(id.len() == 32 && sent.contains(&format!("\nid {id}\n")));

        // Whoever asks sees all of it except the secret
        let said = status(&cfg).unwrap();
        assert!(said.contains("Mill Hill, Kraków, Poland is on the map") && said.contains("\nname Mill Hill\n") && !said.contains(&id), "{said}");

        // The settings name another website: the map it's on stays the one it joined
        let (url, heard) = site(OK);
        cfg.map.url = url;
        assert!(join(&cfg, "Mill Hill", "Kraków").unwrap_err().to_string().contains("map off"));
        assert!(!status(&cfg).unwrap().contains(&page(&cfg.map.url)));

        // Another name is the same board
        moved(&cfg);
        assert!(join(&cfg, "Mill Hill 2", "Kraków").unwrap().starts_with("On the map it's called Mill Hill 2, Kraków now"));
        assert!(status(&cfg).unwrap().starts_with("Mill Hill 2, Kraków is on the map"));
        assert!(heard.join().unwrap().contains(&format!("id {id}\nname Mill Hill 2\narea Kraków\n")));

        let (url, heard) = site(OK);
        cfg.map.url = url;
        moved(&cfg);
        cfg.map.url = NOWHERE.into();
        assert!(leave(&cfg).unwrap().starts_with("Off the map."), "where it joined, whatever the settings say now");
        assert!(heard.join().unwrap().ends_with(&format!("id {id}\ndelete\n.\n")));
        assert_eq!(secret(&cfg), None, "next time it is a new board");
        assert_eq!(every_hour(&cfg).unwrap(), "", "and nothing is sent any more");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn without_internet_it_joins_and_leaves_later() {
        let mut cfg = board("offline");
        assert!(join(&cfg, "Mill Hill", "Kraków").unwrap().contains("tries again every hour"));
        let id = secret(&cfg).unwrap();
        assert!(status(&cfg).unwrap().starts_with("Mill Hill, Kraków joins the map when"), "nothing has arrived yet");
        for (answer, why) in [
            // A hotel's login page
            ("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>", "something other"),
            ("HTTP/1.1 503 Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "503"),
        ] {
            let (url, heard) = site(answer);
            cfg.map.url = url;
            moved(&cfg);
            assert!(every_hour(&cfg).unwrap_err().to_string().contains(why), "{why}");
            assert!(heard.join().unwrap().contains(&format!("id {id}\nname Mill Hill\n")));
        }
        let (url, heard) = site(OK);
        cfg.map.url = url;
        moved(&cfg);
        assert_eq!(every_hour(&cfg).unwrap(), "on the public map as Mill Hill");
        heard.join().unwrap();
        assert!(status(&cfg).unwrap().starts_with("Mill Hill, Kraków is on the map"));
        let quiet = Config { mesh: crate::config::Mesh { enabled: false, ..cfg.mesh.clone() }, ..cfg.clone() };
        assert!(status(&quiet).unwrap().starts_with("Mill Hill, Kraków sends nothing"));
        assert_eq!(every_hour(&quiet).unwrap(), "");

        // A new name that the website doesn't know yet
        cfg.map.url = NOWHERE.into();
        moved(&cfg);
        assert!(join(&cfg, "Hill", "Kraków").unwrap().contains("tries again every hour"));
        assert!(status(&cfg).unwrap().starts_with("Hill, Kraków is the new name on the map when"));

        // Leaving counts at once. Only the deleting has to wait
        assert!(leave(&cfg).unwrap().starts_with("Nothing is sent any more"));
        assert!(status(&cfg).unwrap().starts_with("Off the map."));
        assert!(every_hour(&cfg).is_err());
        assert_eq!(secret(&cfg).as_ref(), Some(&id), "without it nothing could be deleted");
        // And it comes before joining again
        assert!(join(&cfg, "Mill Hill", "Kraków").unwrap_err().to_string().contains("deleted first"));
        assert!(status(&cfg).unwrap().starts_with("Off the map."));
        let (url, heard) = site(OK);
        cfg.map.url = url;
        moved(&cfg);
        assert_eq!(every_hour(&cfg).unwrap(), "deleted from the public map");
        let sent = heard.join().unwrap();
        assert!(sent.ends_with(&format!("id {id}\ndelete\n.\n")) && !sent.contains("name"), "{sent}");
        assert_eq!(every_hour(&cfg).unwrap(), "");
        assert!(status(&cfg).unwrap().starts_with("Not on the map."));
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn a_website_that_never_answers_keeps_nobody() {
        let mut cfg = board("gone");
        // Nothing has arrived, so there is nothing to delete either
        join(&cfg, "Hill", "Town").unwrap();
        let first = secret(&cfg);
        assert_eq!(leave(&cfg).unwrap(), "Off the map. Nothing had arrived there yet.");
        assert_eq!(secret(&cfg), None);
        // One that had something and is gone now
        let (url, heard) = site(OK);
        cfg.map.url = url;
        join(&cfg, "Hill", "Town").unwrap();
        heard.join().unwrap();
        assert_ne!(secret(&cfg), first);
        leave(&cfg).unwrap();
        assert!(join(&cfg, "Hill", "Town").is_err());
        let (url, heard) = site(OK);
        cfg.map.url = url;
        assert!(join(&cfg, "Hill", "Town").unwrap().starts_with("Hill joins the map."));
        heard.join().unwrap();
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
        assert_eq!(secret(&cfg), None);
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
        let other = Config { map: crate::config::Map { url }, ..cfg.clone() };
        moved(&other);
        let leaving = std::thread::spawn(move || leave(&other).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!leaving.is_finished() && !heard.is_finished());
        drop(turn);
        assert!(leaving.join().unwrap().starts_with("Off the map."));
        assert!(heard.join().unwrap().ends_with("delete\n.\n"));
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }
}
