//! Four numbers about the last day for the project's website, if the owner
//! asked for it. Never messages, people's names or anyone's radio key.
//!
//! `curl` does the talking, so this program needs no encryption code.

use crate::config::Config;
use crate::mesh::store::MeshStore;
use crate::proto::companion::hex;
use crate::service::unix_now;
use crate::store::Store;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const HOUR: u64 = 3600;
const ID: &str = "publish_id";

pub fn is_on(cfg: &Config) -> bool {
    !cfg.publish.name.is_empty()
}

/// Publishes once a day from a thread of its own, which sleeps in between.
pub fn start(cfg: &Config) {
    if !is_on(cfg) {
        return;
    }
    let cfg = cfg.clone();
    let run = move || {
        // Not at once, in case something makes the BBS restart over and over
        let mut wait = 600 + u64::from(crate::auth::random::<1>()[0]) * 2;
        let mut last = None;
        loop {
            std::thread::sleep(Duration::from_secs(wait));
            let ok = now(&cfg).map_err(|e| e.to_string());
            wait = if ok.is_ok() { 24 * HOUR } else { HOUR };
            if last.as_ref() != Some(&ok) {
                match &ok {
                    Ok(()) => crate::log!("statistics published as {}", cfg.publish.name),
                    Err(e) => crate::log!("can't publish statistics, trying every hour: {e}"),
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

pub fn now(cfg: &Config) -> Res<()> {
    send(&cfg.publish.url, &report(cfg, unix_now())?)
}

/// Exactly what is sent.
pub fn report(cfg: &Config, now: i64) -> Res<String> {
    // Packets are counted by the hour, so start on one
    let since = (now / 3600 - 24) * 3600;
    let mesh = MeshStore::open(&cfg.mesh_db_path())?;
    let bbs = Store::open(&cfg.db_path())?;
    let minutes = mesh.coverage(since, cfg.mesh.sample_secs as i64 * 5 / 2)?.secs / 60;
    let packets: i64 = mesh.traffic(since)?.iter().filter(|t| t.0 >= 0).map(|t| t.2).sum();
    let repeaters = mesh.nodes()?.iter().filter(|n| n.kind == 2 && n.last_seen >= since).count();
    let people = bbs.count_active(since)?;
    Ok(format!(
        "{}\nname {}\narea {}\nminutes {minutes}\npackets {packets}\nrepeaters {repeaters}\npeople {people}\n.\n",
        head(&bbs)?, cfg.publish.name, cfg.publish.area
    ))
}

/// Asks the website to delete everything it has from this board.
pub fn delete(cfg: &Config) -> Res<()> {
    let bbs = Store::open(&cfg.db_path())?;
    send(&cfg.publish.url, &format!("{}\ndelete\n.\n", head(&bbs)?))?;
    // Next time it is a new board
    bbs.set_meta(ID, "")?;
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
    fn a_report_is_four_numbers_about_the_last_day() {
        let cfg = board("report");
        let mut m = MeshStore::open(&cfg.mesh_db_path()).unwrap();
        for i in 0..=600 {
            m.add_sample(&Sample { ts: NOW - 36_000 + i * 60, uptime: 1000 + i * 60, ..Default::default() }).unwrap();
        }
        m.count(NOW - 7_200, 4, true, 900).unwrap();
        m.count(NOW - 60, 2, false, 100).unwrap();
        m.count(NOW - 60, crate::mesh::store::MALFORMED, false, 7).unwrap();
        m.count(NOW - 30 * 3600, 4, true, 5_000).unwrap();
        for (key, kind, seen) in [(1, 2, NOW - 60), (2, 2, NOW - 90_000), (3, 3, NOW), (4, 2, NOW)] {
            m.heard(&[key; 32], kind, "secret hill", seen).unwrap();
        }
        m.commit().unwrap();
        let s = Store::open(&cfg.db_path()).unwrap();
        for (n, seen) in [("alice", NOW - 60), ("bob", NOW - 3600), ("carol", NOW - 200_000)] {
            s.create_user(n, Level::User, seen).unwrap();
        }
        let r = report(&cfg, NOW).unwrap();
        let (head, rest) = r.split_once("\nname ").unwrap();
        assert_eq!(rest, "Mill Hill\narea Łódź, Poland\nminutes 600\npackets 1000\nrepeaters 2\npeople 2\n.\n");
        assert_eq!(head.len(), "MicroBBS 0.1.0\nid ".len() + 32);
        assert!(!r.contains("alice") && !r.contains("secret"));
        assert_eq!(report(&cfg, NOW).unwrap(), r, "the same board every time");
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
        assert!(!report(&cfg, NOW).unwrap().contains(&id), "after deleting it is a new board");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }
}
