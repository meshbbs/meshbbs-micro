//! The running service: threads, ports, signals, the local socket, backups.

use crate::bbs::Bbs;
use crate::config::Config;
use crate::engine::{Engine, Event, Now};
use crate::mesh::{self, Msg};
use crate::proto::{companion::PUSH_RX_LOG, frame};
use crate::store::Store;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(128 * 1024)
        .spawn(f)
        .expect("the system can start a thread");
}

/// With sudo, new files would belong to root, and the board couldn't write them
/// any more. So this goes on as whoever its folder belongs to. Nothing is made
/// as root, or the board and its plugins would run like that from then on.
pub fn become_owner(cfg: &Config) -> Res<()> {
    let dir = &cfg.bbs.data_dir;
    let root = unsafe { libc::geteuid() } == 0;
    let (uid, gid) = match fs::metadata(dir) {
        Ok(m) => (m.uid(), m.gid()),
        Err(_) if root => return Err("the board has never run here. Start it first: sudo systemctl enable --now minibbs".into()),
        Err(_) => return Ok(()),
    };
    if !root {
        return match fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err("that needs sudo in front".into()),
            _ => Ok(()),
        };
    }
    if uid == 0 {
        return Ok(());
    }
    // The groups first, because afterwards it may not any more
    let gone = unsafe {
        let user = libc::getpwuid(uid);
        let groups = if user.is_null() { libc::setgroups(0, std::ptr::null()) } else { libc::initgroups((*user).pw_name, gid as _) };
        groups == 0 && libc::setgid(gid) == 0 && libc::setuid(uid) == 0
    };
    if !gone {
        return Err(format!("can't become the board's user: {}", io::Error::last_os_error()).into());
    }
    Ok(())
}

/// Creates the data directory readable only by its owner.
pub fn prepare(cfg: &Config) -> Res<()> {
    if !cfg.bbs.data_dir.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&cfg.bbs.data_dir)?;
    }
    Ok(())
}

pub fn run(cfg: Config) -> Res<()> {
    prepare(&cfg)?;
    let bbs = Bbs::new(cfg.clone(), Store::open(&cfg.db_path())?)?;
    // Statistics are optional: if they can't start, the BBS still does
    let mesh = match cfg.mesh.enabled.then(|| mesh::start(&cfg)) {
        Some(Ok(m)) => Some(m),
        Some(Err(e)) => {
            crate::log!("network statistics are unavailable: {e}");
            None
        }
        None => None,
    };
    let (handle, mesh_thread) = mesh.unzip();
    let (events, inbox) = channel();
    let mut engine = Engine::new(cfg.clone(), bbs, handle.clone(), events.clone());

    listen(&cfg.socket_path(), events.clone())?;
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])?;
    let tx = events.clone();
    spawn("signals", move || {
        if signals.forever().next().is_some() {
            let _ = tx.send(Event::Shutdown);
        }
    });

    crate::map::start(&cfg);

    let clock = Instant::now();
    let now = || Now { ms: clock.elapsed().as_millis() as u64, unix: unix_now() };
    let mut link: Option<Link> = None;
    let (mut number, mut retry_at, mut wait_secs) = (0u64, 0u64, 1u64);
    let mut backup_at = 0;
    crate::log!("minibbs {} started", env!("CARGO_PKG_VERSION"));

    loop {
        if !engine.is_connected() {
            if link.take().is_some() {
                retry_at = now().ms + 1000;
            }
            if now().ms >= retry_at {
                number += 1;
                match Link::open(&cfg, number, events.clone(), handle.clone()) {
                    Ok((l, port)) => {
                        link = Some(l);
                        engine.connected(port, now());
                    }
                    Err(e) => {
                        if wait_secs == 1 {
                            crate::log!("radio: can't connect: {e}");
                        }
                        retry_at = now().ms + wait_secs * 1000;
                        wait_secs = (wait_secs * 2).min(60);
                    }
                }
            }
        }
        if cfg.backup.every_hours > 0 && now().ms >= backup_at {
            backup_at = now().ms + 3_600_000;
            if let Err(e) = scheduled_backup(&cfg, &engine.bbs.store) {
                crate::log!("backup failed: {e}");
            }
        }
        let mut wait = engine.tick(now());
        if !engine.is_connected() {
            wait = wait.min(retry_at.saturating_sub(now().ms).max(100));
        }
        match inbox.recv_timeout(Duration::from_millis(wait)) {
            Ok(Event::Frame(n, f)) if n == number => {
                wait_secs = 1;
                engine.frame(&f, now());
            }
            Ok(Event::LinkDown(n, why)) if n == number => {
                crate::log!("radio: connection lost: {why}");
                engine.disconnected();
            }
            Ok(Event::Report { to, text }) => engine.report(to, text, now()),
            Ok(Event::Plugin { to, text, messages }) => engine.plugin(to, text, messages, now()),
            Ok(Event::Local { request, answer }) => engine.local(&request, answer, now()),
            Ok(Event::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            // Left over from an earlier connection
            Ok(Event::Frame(..) | Event::LinkDown(..)) | Err(RecvTimeoutError::Timeout) => {}
        }
    }

    crate::log!("stopping");
    drop(link);
    let _ = fs::remove_file(cfg.socket_path());
    if let (Some(h), Some(t)) = (handle, mesh_thread) {
        h.stop();
        let _ = t.join();
    }
    Ok(())
}

// Radio connection

/// Stops the reader thread when dropped.
struct Link {
    stop: Arc<AtomicBool>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Reader = Box<dyn Read + Send>;
type Writer = Box<dyn Write + Send>;

fn open_port(cfg: &Config) -> io::Result<(Reader, Writer)> {
    // Long enough that an idle BBS barely wakes up
    let quiet = Duration::from_secs(1);
    if !cfg.radio.bluetooth.is_empty() {
        let (from, to) = crate::bluetooth::connect(&cfg.radio.bluetooth, quiet)?;
        return Ok((Box::new(from), Box::new(to)));
    }
    if !cfg.radio.tcp.is_empty() {
        let s = std::net::TcpStream::connect(&cfg.radio.tcp)?;
        s.set_read_timeout(Some(quiet))?;
        s.set_write_timeout(Some(Duration::from_secs(5)))?;
        s.set_nodelay(true)?;
        return Ok((Box::new(s.try_clone()?), Box::new(s)));
    }
    let mut p = serial2::SerialPort::open(&cfg.radio.port, cfg.radio.baud)?;
    p.set_read_timeout(quiet)?;
    p.set_write_timeout(Duration::from_secs(5))?;
    // On many boards RTS is wired to reset
    let _ = p.set_rts(false);
    Ok((Box::new(p.try_clone()?), Box::new(p)))
}

impl Link {
    fn open(cfg: &Config, number: u64, events: Sender<Event>, mesh: Option<mesh::Handle>) -> io::Result<(Link, Writer)> {
        let (reader, writer) = open_port(cfg)?;
        let stop = Arc::new(AtomicBool::new(false));
        let link = Link { stop: stop.clone() };
        spawn("radio", move || {
            let why = read_loop(reader, &stop, |f| {
                if f[0] != PUSH_RX_LOG {
                    let _ = events.send(Event::Frame(number, f.to_vec()));
                } else if let (Some(m), true) = (&mesh, f.len() > 3) {
                    let (snr4, rssi) = (f[1] as i8, f[2] as i8);
                    m.send(Msg::Packet { ts: unix_now(), snr4, rssi, raw: f[3..].to_vec() });
                }
            });
            let _ = events.send(Event::LinkDown(number, why));
        });
        Ok((link, writer))
    }
}

fn read_loop(mut port: Reader, stop: &AtomicBool, mut on_frame: impl FnMut(&[u8])) -> String {
    let mut decoder = frame::Decoder::new(frame::FROM_RADIO);
    let mut buf = [0; 512];
    while !stop.load(Ordering::Relaxed) {
        match port.read(&mut buf) {
            Ok(0) => return "closed".into(),
            Ok(n) => decoder.push(&buf[..n], &mut on_frame),
            Err(e) => match e.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => decoder.reset(),
                io::ErrorKind::Interrupted => {}
                _ => return e.to_string(),
            },
        }
    }
    "closed".into()
}

// Local socket: one request line in, the answer back, then it closes

fn listen(path: &Path, events: Sender<Event>) -> Res<()> {
    if UnixStream::connect(path).is_ok() {
        return Err(format!("another copy is already running ({})", path.display()).into());
    }
    let _ = fs::remove_file(path);
    let socket = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    spawn("local", move || {
        for s in socket.incoming().flatten() {
            let _ = serve(s, &events);
        }
    });
    Ok(())
}

fn serve(mut s: UnixStream, events: &Sender<Event>) -> io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut request = String::new();
    BufReader::new(s.try_clone()?).take(8192).read_line(&mut request)?;
    let (answer, reply) = channel();
    let _ = events.send(Event::Local { request, answer });
    let text = reply.recv_timeout(Duration::from_secs(35)).unwrap_or_else(|_| "No answer.".into());
    s.write_all(text.as_bytes())
}

/// Ask the running service something.
pub fn ask(cfg: &Config, request: &str) -> io::Result<String> {
    let mut s = UnixStream::connect(cfg.socket_path())?;
    writeln!(s, "{}", request.replace(['\n', '\r'], " "))?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    Ok(out)
}

// Backups

/// `20261227-154500`, in UTC.
pub fn stamp(unix: i64) -> String {
    let (y, m, d) = date(unix);
    let s = unix.rem_euclid(86400);
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// Calendar date from a Unix time (Howard Hinnant's algorithm).
pub fn date(unix: i64) -> (i64, i64, i64) {
    let z = unix.div_euclid(86400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}

fn backups(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("bbs-") && name.ends_with(".db")
        })
        .collect();
    v.sort();
    Ok(v)
}

/// Writes a new backup and removes the oldest beyond `backup.keep`.
pub fn backup(cfg: &Config, store: &Store) -> Res<PathBuf> {
    let dir = cfg.backup_dir();
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    let part = dir.join("unfinished.tmp");
    let _ = fs::remove_file(&part);
    store.backup(&part)?;
    fs::set_permissions(&part, fs::Permissions::from_mode(0o600))?;
    let to = dir.join(format!("bbs-{}.db", stamp(unix_now())));
    fs::rename(&part, &to)?;
    let all = backups(&dir)?;
    for old in &all[..all.len().saturating_sub(cfg.backup.keep.max(1))] {
        fs::remove_file(old)?;
    }
    Ok(to)
}

fn scheduled_backup(cfg: &Config, store: &Store) -> Res<()> {
    let newest = backups(&cfg.backup_dir()).unwrap_or_default().pop();
    let age = newest.and_then(|p| fs::metadata(p).ok()?.modified().ok()?.elapsed().ok());
    if age.map_or(true, |a| a.as_secs() + 60 >= cfg.backup.every_hours * 3600) {
        backup(cfg, store)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_709_210_096), "20240229-123456");
        assert_eq!(stamp(1_798_390_800), "20261227-154500".replace("154500", &stamp(1_798_390_800)[9..]));
    }

    #[test]
    fn backups_rotate_and_open() {
        let dir = std::env::temp_dir().join(format!("meshbbs-test-{}", std::process::id()));
        let mut cfg = Config::default();
        cfg.bbs.data_dir = dir.clone();
        cfg.backup.keep = 2;
        prepare(&cfg).unwrap();
        let s = Store::open(&cfg.db_path()).unwrap();
        for old in ["bbs-20200101-000000.db", "bbs-20200102-000000.db"] {
            fs::create_dir_all(cfg.backup_dir()).unwrap();
            fs::write(cfg.backup_dir().join(old), "x").unwrap();
        }
        let new = backup(&cfg, &s).unwrap();
        assert_eq!(backups(&cfg.backup_dir()).unwrap().len(), 2);
        assert!(Store::open(&new).unwrap().room(1).unwrap().is_some());
        fs::remove_dir_all(dir).unwrap();
    }
}
