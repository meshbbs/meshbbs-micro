use meshbbs::config::Config;
use meshbbs::map;
use meshbbs::mesh::report::{self, Query, Totals};
use meshbbs::mesh::store::MeshStore;
use meshbbs::proto::companion::hex;
use meshbbs::service;
use meshbbs::store::{Level, Status, Store, User, UserFilter};
use meshbbs::text::ago;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "\
sudo minibbs [-c config.toml] <command>

  run                              start the BBS
  check                            check the config file
  status                           radio, queue and airtime
  shell <user> [command]           use the BBS as this account
  advert [flood]                   announce the BBS on the air now

  user list | pending
  user approve | ban | unban | delete <name>
  user level <name> user|aide|sysop
  user password <name>             read a new password from the terminal
  room list | add <name> | delete <name>
  audit                            recent moderation actions
  backup                           write a backup now

  mesh [1h|24h|7d] [json|csv]      full network statistics
  map                              is it on the public map, and what does it send
  map <name> <town>                put it there, for example map \"Mill Hill\" \"Kraków\"
  map off                          leave, and delete everything there";

fn main() {
    if let Err(e) = start() {
        eprintln!("minibbs: {e}");
        std::process::exit(1);
    }
}

fn load(path: Option<PathBuf>) -> Res<Config> {
    let usual = Path::new("/etc/meshbbs/config.toml");
    match path.or_else(|| std::env::var_os("MESHBBS_CONFIG").map(PathBuf::from)) {
        Some(p) => Ok(Config::load(&p)?),
        None if usual.exists() => Ok(Config::load(usual)?),
        None => Ok(Config::default()),
    }
}

fn start() -> Res<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut path = None;
    if args.first().is_some_and(|a| a == "-c") && args.len() > 1 {
        path = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(words[..], [] | ["help" | "-h" | "--help"]) {
        println!("{USAGE}");
        return Ok(());
    }
    if matches!(words[..], ["version" | "--version"]) {
        println!("minibbs {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    // For those with more than one board: what we tell them to type is about the same one
    let same = path.as_ref().map_or("sudo minibbs map".into(), |p| format!("sudo minibbs -c {} map", p.display()));
    let cfg = load(path)?;
    if !matches!(words[..], ["check"]) {
        service::become_owner(&cfg)?;
    }
    match words[..] {
        ["run"] => service::run(cfg),
        ["check"] => {
            println!("The config is valid.");
            Ok(())
        }
        ["status"] => ask(&cfg, "status"),
        ["advert"] => ask(&cfg, "advert"),
        ["advert", "flood"] => ask(&cfg, "advert flood"),
        ["shell", user] => shell(&cfg, user),
        ["shell", user, ..] => ask(&cfg, &format!("as {user} {}", words[2..].join(" "))),
        ["mesh", ..] => mesh(&cfg, &words[1..]),
        ["map", ..] => {
            service::prepare(&cfg)?;
            let said = match words[1..] {
                [] => map::status(&cfg)?,
                ["off"] => map::leave(&cfg)?,
                [name, town] if name != "off" => map::join(&cfg, name, town)?,
                _ => return Err(format!("it needs a name and a town, each in quotes:\n  {}", map::HOW).replace("sudo minibbs map", &same).into()),
            };
            println!("{}", said.replace("sudo minibbs map", &same));
            Ok(())
        }
        ["user", ..] | ["room", ..] | ["audit"] | ["backup"] => {
            service::prepare(&cfg)?;
            admin(&cfg, Store::open(&cfg.db_path())?, &words)
        }
        _ => Err(format!("unknown command\n\n{USAGE}").into()),
    }
}

fn ask(cfg: &Config, request: &str) -> Res<()> {
    let answer = service::ask(cfg, request).map_err(|e| format!("the BBS is not running here ({e})"))?;
    println!("{answer}");
    Ok(())
}

fn shell(cfg: &Config, user: &str) -> Res<()> {
    let tty = std::io::stdin().is_terminal();
    loop {
        if tty {
            print!("{user}> ");
            std::io::stdout().flush()?;
        }
        let mut line = String::new();
        if std::io::stdin().lock().read_line(&mut line)? == 0 || line.trim() == "exit" {
            return Ok(());
        }
        if !line.trim().is_empty() {
            ask(cfg, &format!("as {user} {}", line.trim()))?;
        }
    }
}

fn read_password() -> Res<String> {
    let tty = std::io::stdin().is_terminal();
    let echo = |on: &str| std::process::Command::new("stty").arg(on).status();
    if tty {
        eprint!("New password: ");
        echo("-echo")?;
    }
    let mut line = String::new();
    let r = std::io::stdin().lock().read_line(&mut line);
    if tty {
        echo("echo")?;
        eprintln!();
    }
    r?;
    let pw = line.trim_end_matches(['\n', '\r']).to_string();
    if pw.chars().count() < 8 {
        return Err("passwords need at least 8 characters".into());
    }
    Ok(pw)
}

fn admin(cfg: &Config, mut s: Store, words: &[&str]) -> Res<()> {
    let now = service::unix_now();
    let find = |s: &Store, name: &str| -> Res<User> {
        s.user_by_name(name)?.ok_or_else(|| format!("no account named {name}").into())
    };
    let done = match words[1..] {
        ["list"] if words[0] == "user" => return users(&s, UserFilter::All, now),
        ["pending"] => return users(&s, UserFilter::Pending, now),
        ["list"] => {
            for r in s.rooms(Level::Sysop)? {
                let ro = if r.read_only { ", read-only" } else { "" };
                println!("{:>3}  {:<24} {}{ro}  {}", r.id, r.name, r.level.name(), r.descr);
            }
            return Ok(());
        }
        [] if words[0] == "audit" => {
            for (ts, actor, action, target) in s.audit_log(50)? {
                println!("{}  {actor}  {action}  {target}", service::stamp(ts));
            }
            return Ok(());
        }
        [] if words[0] == "backup" => {
            println!("{}", service::backup(cfg, &s)?.display());
            return Ok(());
        }
        ["approve", name] => {
            let u = find(&s, name)?;
            s.set_level(u.id, u.level.max(Level::User))?;
            format!("{name} is approved")
        }
        ["level", name, level] => {
            let u = find(&s, name)?;
            let l = Level::parse(level).ok_or("the level must be user, aide or sysop")?;
            s.set_level(u.id, l)?;
            format!("{name} is now {}", l.name())
        }
        ["ban", name] => {
            s.set_status(find(&s, name)?.id, Status::Banned)?;
            format!("{name} is banned")
        }
        ["unban", name] => {
            s.set_status(find(&s, name)?.id, Status::Active)?;
            format!("{name} can use the BBS again")
        }
        ["delete", name] if words[0] == "user" => {
            let id = find(&s, name)?.id;
            s.delete_user(id)?;
            format!("{name} is deleted")
        }
        ["password", name] => {
            let u = find(&s, name)?;
            s.set_password(u.id, &meshbbs::auth::hash(&read_password()?), false)?;
            format!("password set for {name}")
        }
        ["add", name] if words[0] == "room" => match s.create_room(name, Level::User)? {
            Some(id) => format!("room {name} is number {id}"),
            None => return Err("that name is taken".into()),
        },
        ["delete", name] => {
            let r = s.room_by_name(name)?.ok_or("no such room")?;
            if r.id <= meshbbs::store::LAST_BUILTIN {
                return Err("built-in rooms can't be deleted".into());
            }
            s.delete_room(r.id)?;
            format!("room {name} and its messages are deleted")
        }
        _ => return Err(format!("unknown command\n\n{USAGE}").into()),
    };
    s.audit(now, "(local admin)", &words[..2].join(" "), &words[2..].join(" "))?;
    println!("{done}");
    Ok(())
}

fn users(s: &Store, f: UserFilter, now: i64) -> Res<()> {
    for u in s.users("", f, 10_000)? {
        let status = match u.status {
            Status::Active => "",
            Status::Banned => "banned",
            Status::Until(_) => "suspended",
            Status::Deleted => "deleted",
        };
        println!("{:<20} {:<10} {:>4} ago  {status}", u.name, u.level.name(), ago(now - u.last_seen));
    }
    Ok(())
}

// Network statistics, in full

fn mesh(cfg: &Config, words: &[&str]) -> Res<()> {
    let path = cfg.mesh_db_path();
    if !Path::new(&path).exists() {
        return Err("no network statistics yet".into());
    }
    let s = MeshStore::read(&path)?;
    let (format, rest): (Vec<&str>, Vec<&str>) = words.iter().partition(|w| ["json", "csv"].contains(w));
    let hours = Query::parse(&rest.join(" ")).ok_or("use 1h, 24h or 7d")?.hours;
    let now = service::unix_now();
    let since = now - hours * 3600;
    let t = Totals::load(&s, since)?;
    let nodes = s.nodes()?;
    let cover = s.coverage(since, cfg.mesh.sample_secs as i64 * 5 / 2)?;
    let alts: std::collections::HashMap<String, i64> =
        s.alternates(since)?.into_iter().map(|((w, p), n)| (report::route(w, &p), n)).collect();
    let tables = [
        ("route", &t.routes), ("hub", &t.hubs), ("last_hop", &t.last), ("link", &t.links), ("alternate", &alts),
    ];
    match format.first() {
        Some(&"csv") => {
            println!("metric,item,count");
            println!("total,copies,{}\ntotal,unique,{}\ntotal,covered_seconds,{}", t.copies, t.unique, cover.secs);
            for (h, n) in t.hops.iter().enumerate().filter(|h| *h.1 > 0) {
                println!("hops,{h},{n}");
            }
            for (name, m) in tables {
                for (k, n) in report::ranked(m) {
                    println!("{name},{k},{n}");
                }
            }
        }
        Some(_) => {
            let hops: Vec<String> = t.hops.iter().map(i64::to_string).collect();
            print!(
                "{{\"hours\":{hours},\"copies\":{},\"unique\":{},\"covered_seconds\":{},\"rx_air_seconds\":{},\"noise_dbm\":{},\"hops\":[{}]",
                t.copies, t.unique, cover.secs, cover.rx_air,
                cover.noise.map_or("null".into(), |n| n.to_string()), hops.join(",")
            );
            for (name, m) in tables {
                let items: Vec<String> = report::ranked(m).iter().map(|(k, n)| format!("\"{k}\":{n}")).collect();
                print!(",\"{name}\":{{{}}}", items.join(","));
            }
            println!("}}");
        }
        None => {
            println!("Last {hours} h: {} packets heard, {} unique", t.copies, t.unique);
            println!("Listening for {}h{:02}m of that time", cover.secs / 3600, cover.secs / 60 % 60);
            println!("Packets over 173 bytes are missing: the radio can't report them.\n");
            println!("Hops");
            for (h, n) in t.hops.iter().enumerate().filter(|h| *h.1 > 0) {
                println!("  {h:>2} {n:>7} {}", "#".repeat((n * 50 / t.unique.max(1)) as usize));
            }
            for (name, m) in tables {
                println!("\n{name}");
                for (k, n) in report::ranked(m) {
                    let label = report::resolve(&nodes, k).map_or("", |n| &n.label);
                    println!("  {n:>7}  {}  {label}", if k.is_empty() { "(direct)" } else { k });
                }
            }
            println!("\nRepeaters");
            for n in &nodes {
                let shared = nodes.iter().filter(|o| o.key[0] == n.key[0]).count() > 1;
                let note = if shared { "  shares its 1-byte ID" } else { "" };
                println!("  {}  {:<24} {:>4} ago{note}", hex(&n.key[..3]).to_uppercase(), n.label, ago(now - n.last_seen));
            }
        }
    }
    Ok(())
}
