//! What this radio hears of the mesh, for the public map, if the owner joined:
//! which links and repeaters carried traffic, hour by hour. Never messages,
//! people or their positions.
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
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const ID: &str = "publish_id";
/// The last hour the website has.
const DONE: &str = "publish_hour";
/// After a longer time offline, only the latest hours are sent.
const MOST_HOURS: i64 = 24;
const MOST_LINKS: usize = 200;

pub fn is_on(cfg: &Config) -> bool {
    !cfg.publish.name.is_empty()
}

/// Publishes a few minutes past every hour, from a thread that sleeps until then.
pub fn start(cfg: &Config) {
    if !is_on(cfg) {
        return;
    }
    let cfg = cfg.clone();
    let run = move || {
        // Not every board at the same moment
        let late = 120 + i64::from(crate::auth::random::<1>()[0]) * 2;
        let mut last = None;
        loop {
            let wait = 3600 - (unix_now() - late).rem_euclid(3600);
            std::thread::sleep(Duration::from_secs(wait as u64));
            let ok = now(&cfg).map_err(|e| e.to_string());
            if last.as_ref() != Some(&ok) {
                match &ok {
                    Ok(()) => crate::log!("on the public map as {}", cfg.publish.name),
                    Err(e) => crate::log!("can't reach the public map, trying every hour: {e}"),
                }
                last = Some(ok);
            }
        }
    };
    std::thread::Builder::new()
        .name("publish".into())
        .stack_size(256 * 1024)
        .spawn(run)
        .expect("the system can start a thread");
}

/// Sends every full hour the website doesn't have yet.
pub fn now(cfg: &Config) -> Res<()> {
    let bbs = Store::open(&cfg.db_path())?;
    let this = unix_now() / 3600;
    let done = bbs.meta(DONE)?.and_then(|h| h.parse().ok()).unwrap_or(0);
    send(&cfg.publish.url, &report(cfg, done + 1, this)?)?;
    bbs.set_meta(DONE, &(this - 1).to_string())?;
    Ok(())
}

/// Exactly what is sent about the hours from `from` until `to`.
pub fn report(cfg: &Config, from: i64, to: i64) -> Res<String> {
    let mesh = MeshStore::open(&cfg.mesh_db_path())?;
    let bbs = Store::open(&cfg.db_path())?;
    let nodes = mesh.nodes()?;
    let mut hours = String::new();
    let mut named = BTreeSet::new();
    for h in from.max(to - MOST_HOURS)..to {
        hour(cfg, &mesh, &nodes, h, &mut hours, &mut named)?;
    }
    let mut out = format!("{}\nname {}\narea {}\n", head(&bbs)?, cfg.publish.name, cfg.publish.area);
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

/// Asks the website to delete everything it has from this board.
pub fn delete(cfg: &Config) -> Res<()> {
    let bbs = Store::open(&cfg.db_path())?;
    send(&cfg.publish.url, &format!("{}\ndelete\n.\n", head(&bbs)?))?;
    // Next time it is a new board
    bbs.set_meta(ID, "")?;
    bbs.set_meta(DONE, "")?;
    Ok(())
}

/// The id is random. It is how the website knows it is the same board again,
/// so it is a secret between the two.
fn head(bbs: &Store) -> Res<String> {
    let id = match bbs.meta(ID)?.filter(|i| !i.is_empty()) {
        Some(i) => i,
        None => {
            let i = hex(&crate::auth::random::<16>());
            bbs.set_meta(ID, &i)?;
            i
        }
    };
    Ok(format!("MicroBBS {}\nid {id}", env!("CARGO_PKG_VERSION")))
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
    const HOUR: i64 = NOW / 3600;

    fn board(test: &str) -> Config {
        let mut cfg = Config::default();
        cfg.bbs.data_dir = std::env::temp_dir().join(format!("meshbbs-publish-{test}-{}", std::process::id()));
        (cfg.publish.name, cfg.publish.area) = ("Mill Hill".into(), "Łódź, Poland".into());
        crate::service::prepare(&cfg).unwrap();
        cfg
    }

    /// A website that gives one answer. Returns its address and what it heard.
    fn site(answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/publish", l.local_addr().unwrap());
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
        let s = Store::open(&cfg.db_path()).unwrap();
        s.create_user("alice", Level::User, NOW).unwrap();
        let r = report(&cfg, h, h + 1).unwrap();
        let (head, rest) = r.split_once("\nname ").unwrap();
        assert_eq!(head.len(), "MicroBBS 0.3.0\nid ".len() + 32);
        let expected = format!(
            "Mill Hill\narea Łódź, Poland\n\
             repeater a309090909090909 50.06143 -19.93700 node 0 hour 1\n\
             repeater 2f09090909090909 - - node 1 hour 1\n\
             hour {h} 30 900 11 4/0/4/3/0 -117 1.7\n\
             heard 2f09090909090909 7\nheard a309090909090909 6\n\
             link a309090909090909 2f09090909090909 4\nlink 2f09090909090909 a309090909090909 1\n.\n"
        );
        assert_eq!(rest, expected);
        assert_eq!(report(&cfg, h, h + 1).unwrap(), r, "the same board every time");
        assert_eq!(report(&cfg, 0, h + 1).unwrap().matches("\nhour ").count(), MOST_HOURS as usize);
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn only_the_right_answer_counts() {
        let mut cfg = board("send");
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nOK\n";
        let (url, heard) = site(ok);
        cfg.publish.url = url;
        now(&cfg).unwrap();
        let said = heard.join().unwrap();
        let id = said.lines().find_map(|l| l.strip_prefix("id ")).unwrap().to_string();
        assert!(said.starts_with("POST /publish") && !said.to_lowercase().contains("user-agent"), "{said}");

        for (answer, why) in [
            ("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>", "something other"),
            ("HTTP/1.1 503 Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "503"),
        ] {
            let (url, heard) = site(answer);
            cfg.publish.url = url;
            assert!(now(&cfg).unwrap_err().to_string().contains(why), "{why}");
            assert!(delete(&Config { publish: crate::config::Publish { url: "http://127.0.0.1:1/".into(), ..cfg.publish.clone() }, ..cfg.clone() }).is_err());
            assert!(heard.join().unwrap().contains(&id), "a failure keeps the id");
        }

        let (url, heard) = site(ok);
        cfg.publish.url = url;
        delete(&cfg).unwrap();
        assert!(heard.join().unwrap().ends_with(&format!("id {id}\ndelete\n.\n")));
        assert!(!report(&cfg, HOUR, HOUR + 1).unwrap().contains(&id), "after deleting it is a new board");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }
}
