//! Commands the owner added: small programs, run when someone asks.
//!
//! What the person typed arrives on standard input, never as part of a command
//! line. What the program prints is the answer. It can't send anything unasked,
//! and its answers share the airtime limit with everything else.

use crate::config::Config;
use crate::store::Level;
use crate::text::{self, one_line, Lang};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

/// Commands and help topics of the BBS. A plugin can't have one of these names.
pub const BUILT_IN: &[&str] = &[
    "ABOUT", "ACCT", "AIDE", "ALL", "BAN", "BANNED", "CANCEL", "CLOSEACCESS", "GUESTROOM", "HELP", "LANG", "LOGIN",
    "LOGOUT", "MAIL", "MESH", "OPENACCESS", "PASSWD", "PENDING", "PEOPLE", "PING", "PROFILE", "READ", "REGISTER",
    "SEARCH", "SEEN", "STATS", "STOP", "SYSOP", "TIMEOUT", "UNBAN", "WHOAMI", "WHOIS", "WRITE",
];

/// Most programs running at once: a Pi Zero is small.
const MOST: usize = 2;
static RUNNING: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    pub text: String,
    pub user: String,
    pub level: Level,
    pub lang: Lang,
}

/// Returns at once. `done` gets the answer later, on another thread.
pub fn start(cfg: &Config, call: Call, done: impl FnOnce(String) + Send + 'static) {
    if RUNNING.fetch_add(1, Ordering::Relaxed) >= MOST {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
        return done(text::PLUGIN_BUSY.get(call.lang).into());
    }
    let cfg = cfg.clone();
    std::thread::Builder::new()
        .name("plugin".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let answer = run(&cfg, &call).unwrap_or_else(|e| {
                crate::log!("plugin {}: {e}", call.name);
                text::PLUGIN_BAD.fill(call.lang, &[&call.name.to_uppercase()])
            });
            RUNNING.fetch_sub(1, Ordering::Relaxed);
            done(answer)
        })
        .expect("the system can start a thread");
}

fn run(cfg: &Config, call: &Call) -> Result<String, String> {
    let p = cfg.plugins.get(&call.name).ok_or("not in the config")?;
    let err = |e: std::io::Error| format!("{}: {e}", p.run);
    // A folder of its own, to keep things in
    let dir = cfg.bbs.data_dir.join("plugins").join(&call.name);
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(err)?;
    let most = cfg.tx.dm_bytes * p.messages.min(cfg.tx.max_parts);
    let mut child = Command::new(&p.run)
        .env_clear()
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env("HOME", &dir)
        .env("MESHBBS_COMMAND", &call.name)
        .env("MESHBBS_USER", &call.user)
        .env("MESHBBS_LEVEL", call.level.name())
        .env("MESHBBS_LANG", call.lang.code())
        .env("MESHBBS_BYTES", most.to_string())
        .current_dir(&dir)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(err)?;
    // A program that doesn't read its input is fine too
    let _ = child.stdin.take().expect("it was piped").write_all(format!("{}\n", call.text).as_bytes());
    let from = child.stdout.take().expect("it was piped");
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = from.take(4096).read_to_end(&mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(Duration::from_secs(p.seconds));
    let mut status = None;
    for _ in 0..if out.is_ok() { 20 } else { 0 } {
        status = child.try_wait().map_err(err)?;
        if status.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Whatever it may have left running goes too
    // SAFETY: only signals the process group created above.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    let out = out.map_err(|_| format!("stopped after {} seconds", p.seconds))?;
    if let Some(s) = status.filter(|s| s.code().is_some_and(|c| c != 0)) {
        return Err(s.to_string());
    }
    let out = String::from_utf8_lossy(&out);
    let lines: Vec<String> = out.lines().map(|l| one_line(l).trim().to_string()).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        return Err("it printed nothing".into());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Plugin;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    fn with(name: &str, script: &str) -> (Config, Call) {
        let mut cfg = Config::default();
        cfg.bbs.data_dir = std::env::temp_dir().join(format!("meshbbs-plugin-{name}-{}", std::process::id()));
        crate::service::prepare(&cfg).unwrap();
        let path = cfg.bbs.data_dir.join("program");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let run = path.to_string_lossy().into();
        cfg.plugins.insert(name.into(), Plugin { run, seconds: 1, ..Default::default() });
        let call = Call { name: name.into(), text: "$(id) -x; ż".into(), user: "bob".into(), level: Level::User, lang: Lang::En };
        (cfg, call)
    }

    #[test]
    fn it_gets_the_text_and_who_asked_and_nothing_else() {
        std::env::set_var("MESHBBS_TEST_SECRET", "x");
        let (cfg, call) = with("echo", "read -r q; echo \"$MESHBBS_USER $MESHBBS_LEVEL $MESHBBS_LANG $MESHBBS_BYTES [$q]\"; printf '\\n a\\007b \\n'; echo \"$# $MESHBBS_TEST_SECRET\"; pwd > here");
        assert_eq!(run(&cfg, &call).unwrap(), "bob user en 450 [$(id) -x; ż]\na b\n0");
        assert!(cfg.bbs.data_dir.join("plugins/echo/here").exists(), "it can keep files in its own folder");
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn a_bad_program_harms_nobody() {
        for (name, script, why) in [
            ("fails", "echo half; exit 3", "3"),
            ("silent", "true", "nothing"),
            ("hangs", "echo x; sleep 60", "stopped"),
            ("ignores", "trap '' TERM HUP; sleep 60 & wait", "stopped"),
        ] {
            let (cfg, call) = with(name, script);
            let began = Instant::now();
            let e = run(&cfg, &call).unwrap_err();
            assert!(e.contains(why), "{name}: {e}");
            assert!(began.elapsed() < Duration::from_secs(5), "{name}");
            std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
        }
        // Endless output is cut off, and the program stopped
        let (cfg, call) = with("floods", "while :; do echo spam; done");
        assert!(run(&cfg, &call).unwrap().len() <= 4096);
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
        let (mut cfg, call) = with("missing", "");
        cfg.plugins.get_mut("missing").unwrap().run = "/nowhere/program".into();
        assert!(run(&cfg, &call).is_err());
        std::fs::remove_dir_all(&cfg.bbs.data_dir).unwrap();
    }

    #[test]
    fn every_command_of_the_bbs_is_reserved() {
        for w in include_str!("bbs.rs").split('"') {
            if w.len() >= 3 && w.bytes().all(|b| b.is_ascii_uppercase()) {
                assert!(BUILT_IN.contains(&w), "{w}");
            }
        }
    }
}
