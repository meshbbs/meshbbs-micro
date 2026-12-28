//! The bulletin board: turns one incoming message into a reply.
//!
//! Knows nothing about radios. Replies are returned as message-sized parts,
//! and a reading position only moves once the part that carried the message
//! has been confirmed, so a lost packet never hides a message.

use crate::auth;
use crate::config::Config;
use crate::mesh::report::Query;
use crate::plugin::Call;
use crate::proto::companion::PubKey;
use crate::store::*;
use crate::text::{self, ago, one_line, Lang, T};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hash;

/// Who sent a message, and how it reached us.
#[derive(Debug, Clone, Default)]
pub struct Caller {
    pub key: PubKey,
    /// Set for the local shell, which acts as an existing account.
    pub local: Option<i64>,
    pub hops: Option<u8>,
    pub snr4: Option<i8>,
}

/// "This user has now received messages up to `id` in this room."
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub user: i64,
    pub room: i64,
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Part {
    pub text: String,
    pub mark: Option<Mark>,
}

#[derive(Debug, PartialEq)]
pub enum Reply {
    Parts(Vec<Part>),
    /// Announce the board to the network, and say this.
    Advert(Vec<Part>),
    /// A network report, answered by the statistics thread.
    Mesh(Query, Lang),
    /// Answered by a program the owner added.
    Plugin(Call),
    /// Say nothing: replying to abuse would spend the airtime it wastes.
    Silent,
}

struct Draft {
    room: i64,
    body: String,
    at: i64,
}

#[derive(Default)]
struct Session {
    /// Next message for F, or for R.
    forward: Option<(i64, i64)>,
    back: Option<(i64, i64)>,
    more: VecDeque<String>,
    draft: Option<Draft>,
    mail_shown: i64,
    used: i64,
}

pub struct Bbs {
    pub store: Store,
    cfg: Config,
    sessions: HashMap<i64, Session>,
    recent: HashMap<PubKey, VecDeque<i64>>,
    logins: HashMap<PubKey, VecDeque<i64>>,
    /// The same by account name, and under "" for all of them together: new
    /// radio keys cost an attacker nothing.
    guessed: HashMap<String, VecDeque<i64>>,
    joined: HashMap<(), VecDeque<i64>>,
    welcomed: HashMap<PubKey, VecDeque<i64>>,
    /// Questions to plugins, by plugin and person. Person 0 is everybody.
    asked: HashMap<(String, i64), VecDeque<i64>>,
    refused: HashMap<(String, i64), VecDeque<i64>>,
    reports: VecDeque<i64>,
    report_by: HashMap<PubKey, i64>,
    owners: HashSet<PubKey>,
}

const PAGE: i64 = 5;
const DRAFT_SECS: i64 = 3600;

const HELP_NEW: T = T(
    "REGISTER <name> to join. MESH = network stats, PING, ABOUT, LANG pl",
    "REGISTER <nazwa> = konto. MESH = statystyki sieci, PING, ABOUT, LANG en",
);
const HELP: T = T(
    "K rooms, C <n> enter, N new, G next unread, E <text> post, R older, S scan, M mail. H read|write|mail|people|acct|mesh",
    "K pokoje, C <n> wejdz, N nowe, G dalej, E <tekst> pisz, R starsze, S lista, M poczta. H read|write|mail|people|acct|mesh",
);
const TOPICS: &[(&str, Level, T)] = &[
    ("READ", Level::User, T(
        "N new, F [id] forward, R [id] back, S headers, G next room with unread, SEARCH <text>, .FF skip all, + more",
        "N nowe, F [id] w przod, R [id] wstecz, S naglowki, G nastepny pokoj, SEARCH <tekst>, .FF pomin, + dalej",
    )),
    ("WRITE", Level::User, T(
        "E <text> posts. E alone = long text in parts, '.' posts it, CANCEL drops it. D <id> deletes",
        "E <tekst> publikuje. Samo E = dlugi tekst w czesciach, '.' publikuje, CANCEL usuwa. D <id> kasuje",
    )),
    ("MAIL", Level::User, T(
        "M opens your mail. There: E <name> <text> sends, N new, R older, D <id> deletes",
        "M otwiera poczte. Tam: E <nazwa> <tekst> wysyla, N nowe, R starsze, D <id> kasuje",
    )),
    ("PEOPLE", Level::User, T(
        "W active now, U [text] accounts, SEEN <name>, B <name> block or unblock",
        "W aktywni, U [tekst] konta, SEEN <nazwa>, B <nazwa> blokuj lub odblokuj",
    )),
    ("ACCT", Level::Unapproved, T(
        "WHOAMI, PROFILE <name shown>, LANG en|pl, PASSWD <new> to add a device, Q unlink this device",
        "WHOAMI, PROFILE <wyswietlana nazwa>, LANG en|pl, PASSWD <nowe> dla innego urzadzenia, Q odlacz",
    )),
    ("AIDE", Level::Aide, T(
        "PENDING, V <name> approve, BAN <name>, TIMEOUT <name> <days>, .ER edit room, .EU <name> <shown name>",
        "PENDING, V <nazwa> zatwierdz, BAN <nazwa>, TIMEOUT <nazwa> <dni>, .ER pokoj, .EU <nazwa> <wyswietlana>",
    )),
    ("SYSOP", Level::Sysop, T(
        "UNBAN .AIDE .SYSOP .USER .DU .PW <name>, .C .DR <room>, .AD announce, OPENACCESS CLOSEACCESS, GUESTROOM <room>|OFF",
        "UNBAN .AIDE .SYSOP .USER .DU .PW <nazwa>, .C .DR <pokoj>, .AD oglos, OPENACCESS CLOSEACCESS, GUESTROOM <pokoj>|OFF",
    )),
];

type Lines = Vec<String>;

impl Bbs {
    pub fn new(cfg: Config, store: Store) -> Result<Bbs> {
        let b = Bbs {
            store,
            cfg,
            sessions: HashMap::new(),
            recent: HashMap::new(),
            logins: HashMap::new(),
            guessed: HashMap::new(),
            joined: HashMap::new(),
            welcomed: HashMap::new(),
            asked: HashMap::new(),
            refused: HashMap::new(),
            reports: VecDeque::new(),
            report_by: HashMap::new(),
            owners: HashSet::new(),
        };
        if !b.guest_room()?.is_empty() {
            b.store.create_room(&b.guest_room()?, Level::User)?;
        }
        Ok(b)
    }

    /// This key belongs to whoever set up the radio: they are sysop, now or
    /// when they register.
    pub fn owner(&mut self, key: PubKey, now: i64) -> Result<()> {
        if self.owners.insert(key) {
            if let Some(u) = self.store.user_by_key(&key)?.filter(|u| u.level < Level::Sysop) {
                self.store.set_level(u.id, Level::Sysop)?;
                self.store.audit(now, "(radio)", "sysop", &u.name)?;
            }
        }
        Ok(())
    }

    /// Called when the radio confirms delivery of a part.
    pub fn delivered(&self, m: Mark) -> Result<()> {
        self.store.mark_read(m.user, m.room, m.id)
    }

    pub fn handle(&mut self, who: &Caller, input: &str, now: i64) -> Reply {
        if who.local.is_none() && !allow(&mut self.recent, who.key, now, 60, self.cfg.tx.commands_per_min) {
            return Reply::Silent;
        }
        match self.dispatch(who, input, now) {
            Ok(r) => r,
            Err(e) => {
                crate::log!("storage error: {e}");
                self.say(vec![text::OOPS.get(self.cfg.lang()).into()])
            }
        }
    }

    // Settings a sysop can change while the BBS runs

    fn require_verify(&self) -> Result<bool> {
        Ok(self.store.meta("require_verify")?.map_or(self.cfg.bbs.require_verify, |v| v == "1"))
    }

    fn guest_room(&self) -> Result<String> {
        Ok(self.store.meta("guest_room")?.unwrap_or_else(|| self.cfg.bbs.guest_room.clone()))
    }

    /// The door for people awaiting approval. Never a private room, whatever
    /// the settings say.
    fn porch(&self) -> Result<Option<Room>> {
        let r = self.store.room_by_name(&self.guest_room()?)?;
        Ok(r.filter(|r| r.level <= Level::User && r.id != MAIL))
    }

    fn may_enter(&self, u: &User, r: &Room) -> Result<bool> {
        if u.level == Level::Unapproved {
            return Ok(self.porch()?.is_some_and(|p| p.id == r.id));
        }
        Ok(r.level <= u.level)
    }

    /// Rooms this person can use. People awaiting approval get the guest room.
    fn rooms_for(&self, u: &User) -> Result<Vec<Room>> {
        if u.level == Level::Unapproved {
            return Ok(self.porch()?.into_iter().collect());
        }
        self.store.rooms(u.level)
    }

    /// The room they are in, falling back to one they can use.
    fn current_room(&self, u: &User) -> Result<Option<Room>> {
        if let Some(r) = self.store.room(u.room)? {
            if self.may_enter(u, &r)? {
                return Ok(Some(r));
            }
        }
        let first = self.rooms_for(u)?.into_iter().next();
        if let Some(r) = &first {
            self.store.set_room(u.id, r.id)?;
        }
        Ok(first)
    }

    // Building replies

    fn say(&self, lines: Lines) -> Reply {
        let mark = None;
        let parts = text::pack(&lines, self.cfg.tx.dm_bytes);
        Reply::Parts(parts.into_iter().map(|text| Part { text, mark }).collect())
    }

    /// Send as much of a list as the limit allows and keep the rest for `+`.
    fn list(&mut self, user: i64, lines: Lines, lang: Lang) -> Reply {
        let (max, most) = (self.cfg.tx.dm_bytes, self.cfg.tx.max_parts);
        let mut parts = text::pack(&lines, max);
        let s = self.sessions.entry(user).or_default();
        s.more.clear();
        if parts.len() > most {
            let hint = text::MORE.get(lang);
            parts = text::pack(&lines, max - hint.len() - 1);
            s.more = parts.split_off(most.min(parts.len())).into_iter().take(40).collect();
            if let Some(last) = parts.last_mut() {
                last.push('\n');
                last.push_str(hint);
            }
        }
        Reply::Parts(parts.into_iter().map(|text| Part { text, mark: None }).collect())
    }

    fn more(&mut self, user: i64, lang: Lang) -> Reply {
        let rest: Lines = self.sessions.entry(user).or_default().more.drain(..).collect();
        if rest.is_empty() {
            return self.say(vec![text::NO_MORE.get(lang).into()]);
        }
        self.list(user, rest, lang)
    }

    /// Lay out messages. If they don't fit, later ones are left for next time,
    /// but a single long message is always sent whole.
    fn show(
        &self,
        u: &User,
        head: Option<String>,
        msgs: &[Message],
        now: i64,
        mark: Option<bool>,
        tail: impl Fn(usize) -> Option<String>,
    ) -> (Reply, usize) {
        let max = self.cfg.tx.dm_bytes;
        let mut n = msgs.len();
        loop {
            let mut items: Vec<(Option<i64>, String)> = Vec::new();
            items.extend(head.clone().map(|h| (None, h)));
            items.extend(msgs[..n].iter().map(|m| (Some(m.id), line(u, m, now))));
            items.extend(tail(n).map(|t| (None, t)));
            let mut parts = lay_out(&items, max);
            if parts.len() > self.cfg.tx.max_parts && n > 1 {
                n -= 1;
                continue;
            }
            // Newest-first pages count as read only once all of it arrived.
            if mark == Some(true) {
                let newest = msgs[..n].iter().map(|m| m.id).max();
                parts.iter_mut().for_each(|p| p.1 = None);
                if let Some(p) = parts.last_mut() {
                    p.1 = newest;
                }
            }
            let room = msgs.first().map_or(0, |m| m.room);
            let parts = parts
                .into_iter()
                .map(|(text, id)| Part {
                    text,
                    mark: id.filter(|_| mark.is_some()).map(|id| Mark { user: u.id, room, id }),
                })
                .collect();
            return (Reply::Parts(parts), n);
        }
    }

    // Commands

    fn dispatch(&mut self, who: &Caller, input: &str, now: i64) -> Result<Reply> {
        let input = input.trim();
        let input = input.strip_prefix('!').unwrap_or(input).trim();
        let (verb, arg) = match input.split_once(char::is_whitespace) {
            Some((v, a)) => (v.to_uppercase(), a.trim()),
            None => (input.to_uppercase(), ""),
        };
        // The short forms NanoBBS uses
        let verb = match verb.as_str() {
            "P" => "PENDING".to_string(),
            ".A" => ".AIDE".to_string(),
            _ => verb,
        };
        let verb = verb.as_str();

        let user = match who.local {
            Some(id) => self.store.user_by_id(id)?,
            None => self.store.user_by_key(&who.key)?,
        };
        let lang = user
            .as_ref()
            .and_then(|u| u.lang.as_deref())
            .and_then(Lang::parse)
            .unwrap_or(self.cfg.lang());
        let t = |p: T| vec![p.get(lang).to_string()];

        if let Some(u) = &user {
            match u.status {
                Status::Banned | Status::Deleted => return Ok(Reply::Silent),
                Status::Until(end) if end > now => {
                    let left = ago(end - now + 59);
                    return Ok(self.say(vec![text::SUSPENDED.fill(lang, &[&left])]));
                }
                Status::Until(_) => self.store.set_status(u.id, Status::Active)?,
                Status::Active => {}
            }
        }

        // Open to everyone, registered or not
        match verb {
            "PING" => {
                let snr = who.snr4.map_or("?".into(), |s| format!("{:.1}", s as f32 / 4.0));
                let line = match who.hops {
                    Some(h) => text::PING_HOPS.fill(lang, &[&snr, &h]),
                    None => text::PING_DIRECT.fill(lang, &[&snr]),
                };
                return Ok(self.say(vec![line]));
            }
            "ABOUT" => {
                let v = env!("CARGO_PKG_VERSION");
                return Ok(self.say(vec![text::ABOUT.fill(lang, &[&v, &self.cfg.bbs.source_url])]));
            }
            "MESH" => return Ok(self.mesh(who, arg, lang, now)),
            _ => {}
        }

        let Some(mut u) = user else {
            return self.guest(who, verb, arg, lang, now);
        };
        self.store.touch(u.id, now)?;
        self.session(u.id, now);

        // While writing a long message, everything is text until '.' or CANCEL
        if let Some(r) = self.drafting(&u, input, verb, lang, now)? {
            return Ok(r);
        }

        let reply = match verb {
            "" => self.say(t(text::UNKNOWN)),
            "+" => self.more(u.id, lang),
            "H" | "HELP" | "?" => self.help(&u, arg, lang),
            "REGISTER" => self.say(vec![text::REG_ALREADY.fill(lang, &[&u.name])]),
            "LOGIN" => self.login(who, arg, lang, now)?,
            "WHOAMI" => {
                let room = self.current_room(&u)?.map_or("-".into(), |r| r.name);
                self.say(vec![text::WHOAMI.fill(lang, &[&u.name, &u.level.name(), &room])])
            }
            "LANG" => match Lang::parse(arg) {
                Some(l) => {
                    self.store.set_lang(u.id, l.code())?;
                    self.say(vec![text::DONE.get(l).into()])
                }
                None => self.say(t(text::LANG_USAGE)),
            },
            "PASSWD" => {
                if arg.chars().count() < 8 || arg.len() > 100 {
                    return Ok(self.say(t(text::PASSWD_USAGE)));
                }
                self.store.set_password(u.id, &auth::hash(arg), false)?;
                self.say(t(text::PASSWD_OK))
            }
            "PROFILE" => {
                let name = one_line(arg);
                if name.is_empty() || name.chars().count() > 24 {
                    return Ok(self.say(t(text::PROFILE_USAGE)));
                }
                let done = self.set_display(u.id, &name)?;
                self.say(t(if done { text::DONE } else { text::PROFILE_USAGE }))
            }
            "Q" | "Q!" | "LOGOUT" => {
                if !u.has_password && verb != "Q!" {
                    return Ok(self.say(t(text::LOGOUT_NOPW)));
                }
                self.store.unlink_key(&who.key)?;
                self.sessions.remove(&u.id);
                self.say(t(text::LOGOUT_OK))
            }
            _ if self.cfg.plugin(verb).is_some() => {
                let name = self.cfg.plugin(verb).expect("just checked").0.clone();
                if u.level < self.cfg.plugins[&name].level() {
                    return Ok(self.say(t(text::DENIED)));
                }
                let (person, board) = (self.cfg.plugins[&name].per_person, self.cfg.plugins[&name].per_board);
                if !allow(&mut self.asked, (name.clone(), u.id), now, 3600, person)
                    || !allow(&mut self.asked, (name.clone(), 0), now, 3600, board)
                {
                    // Told once an hour: more would spend the airtime this saves
                    if !allow(&mut self.refused, (name, u.id), now, 3600, 1) {
                        return Ok(Reply::Silent);
                    }
                    return Ok(self.say(t(text::PLUGIN_ENOUGH)));
                }
                return Ok(Reply::Plugin(Call { name, text: one_line(arg), user: u.name, level: u.level, lang }));
            }
            _ => {
                let Some(room) = self.current_room(&u)? else {
                    return Ok(self.say(t(text::PENDING_ACCT)));
                };
                u.room = room.id;
                match self.in_room(&u, &room, verb, arg, lang, now)? {
                    Some(r) => r,
                    None => match self.moderate(&u, &room, verb, arg, lang, now)? {
                        Some(r) => r,
                        None => self.say(t(text::UNKNOWN)),
                    },
                }
            }
        };
        self.mail_hint(&u, reply, lang)
    }

    /// Someone whose key we don't know yet.
    fn guest(&mut self, who: &Caller, verb: &str, arg: &str, lang: Lang, now: i64) -> Result<Reply> {
        let t = |p: T| vec![p.get(lang).to_string()];
        Ok(match verb {
            "REGISTER" => {
                let name = arg;
                let ok = (3..=20).contains(&name.len())
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    && !["system", "sysop", "admin"].iter().any(|r| r.eq_ignore_ascii_case(name));
                if !ok {
                    return Ok(self.say(t(text::REG_USAGE)));
                }
                if self.store.name_taken(name)? {
                    return Ok(self.say(vec![text::REG_TAKEN.fill(lang, &[&name])]));
                }
                let owner = self.owners.contains(&who.key);
                if !owner && !allow(&mut self.joined, (), now, 3600, 10) {
                    return Ok(Reply::Silent);
                }
                let open = owner || !self.require_verify()?;
                let level = match open {
                    _ if owner => Level::Sysop,
                    true => Level::User,
                    false => Level::Unapproved,
                };
                let id = self.store.create_user(name, level, now)?;
                self.store.link_key(&who.key, id, now)?;
                self.store.audit(now, name, "register", "")?;
                if !open {
                    let more = self.store.users("", UserFilter::Pending, 1000)?.len().saturating_sub(1);
                    let note = match more {
                        0 => format!("{name} is waiting for approval: V {name}"),
                        n => format!("{name} is waiting for approval, and {n} more: PENDING"),
                    };
                    for s in self.store.users("", UserFilter::Active, 1000)? {
                        if s.level == Level::Sysop {
                            self.store.notify(s.id, &note, now)?;
                        }
                    }
                }
                let msg = match open {
                    _ if owner => text::REG_SYSOP,
                    true => text::REG_OK,
                    false => text::REG_PENDING,
                };
                self.say(vec![msg.fill(lang, &[&name])])
            }
            "LOGIN" => self.login(who, arg, lang, now)?,
            "H" | "HELP" | "?" => self.say(t(HELP_NEW)),
            // Twice an hour at most, so two bots can't greet each other forever
            _ if !allow(&mut self.welcomed, who.key, now, 3600, 2) => Reply::Silent,
            _ => self.say(vec![text::WELCOME.fill(lang, &[&self.cfg.bbs.name])]),
        })
    }

    fn login(&mut self, who: &Caller, arg: &str, lang: Lang, now: i64) -> Result<Reply> {
        let Some((name, pw)) = arg.split_once(char::is_whitespace) else {
            return Ok(self.say(vec![text::LOGIN_USAGE.get(lang).into()]));
        };
        // Successes count too, or an attacker with an account could start over
        let account = name.trim_start_matches('@').to_ascii_lowercase();
        if who.local.is_some()
            || !allow(&mut self.logins, who.key, now, 3600, 5)
            || !allow(&mut self.guessed, account, now, 3600, 10)
            || !allow(&mut self.guessed, String::new(), now, 3600, 30)
        {
            return Ok(Reply::Silent);
        }
        let user = self.store.user_by_name(name)?.filter(|u| u.status == Status::Active);
        let saved = match &user {
            Some(u) => self.store.password(u.id)?,
            None => None,
        };
        let (Some(u), Some((hash, temporary))) = (user, saved) else {
            return Ok(self.say(vec![text::LOGIN_BAD.get(lang).into()]));
        };
        if !auth::verify(pw.trim(), &hash) {
            self.store.audit(now, name, "login-failed", "")?;
            return Ok(self.say(vec![text::LOGIN_BAD.get(lang).into()]));
        }
        self.store.link_key(&who.key, u.id, now)?;
        if temporary {
            // It crossed the air once already, so make it useless now.
            self.store.set_password(u.id, &auth::hash(&auth::temporary()), true)?;
            return Ok(self.say(vec![text::MUST_CHANGE.get(lang).into()]));
        }
        Ok(self.say(vec![text::LOGIN_OK.fill(lang, &[&u.name])]))
    }

    fn mesh(&mut self, who: &Caller, arg: &str, lang: Lang, now: i64) -> Reply {
        let m = &self.cfg.mesh;
        if !m.enabled {
            return self.say(vec![text::MESH_OFF.get(lang).into()]);
        }
        let Some(q) = Query::parse(arg) else {
            return self.say(vec![text::MESH_HELP.get(lang).into()]);
        };
        if who.local.is_none() {
            self.reports.retain(|t| now - t < 60);
            self.report_by.retain(|_, t| now - *t < m.user_interval_secs as i64);
            if self.reports.len() >= m.reports_per_min || self.report_by.contains_key(&who.key) {
                return Reply::Silent;
            }
            self.reports.push_back(now);
            self.report_by.insert(who.key, now);
        }
        Reply::Mesh(q, lang)
    }

    fn help(&self, u: &User, arg: &str, lang: Lang) -> Reply {
        let arg = arg.to_uppercase();
        if arg == "MESH" {
            return self.say(vec![text::MESH_HELP.get(lang).into()]);
        }
        if let Some((_, _, t)) = TOPICS.iter().find(|(n, l, _)| *n == arg && *l <= u.level) {
            return self.say(vec![t.get(lang).into()]);
        }
        if let Some((_, p)) = self.cfg.plugin(&arg).filter(|(_, p)| p.level() <= u.level) {
            return self.say(vec![if p.help.is_empty() { arg } else { p.help.clone() }]);
        }
        let mut s = HELP.get(lang).to_string();
        for (name, level) in [("aide", Level::Aide), ("sysop", Level::Sysop)] {
            if u.level >= level {
                s.push('|');
                s.push_str(name);
            }
        }
        let more: Vec<String> =
            self.cfg.plugins.iter().filter(|(_, p)| p.level() <= u.level).map(|(n, _)| n.to_uppercase()).collect();
        if !more.is_empty() {
            return self.say(vec![s, text::PLUGINS.fill(lang, &[&more.join(" ")])]);
        }
        self.say(vec![s])
    }

    fn drafting(&mut self, u: &User, input: &str, verb: &str, lang: Lang, now: i64) -> Result<Option<Reply>> {
        let limit = self.cfg.bbs.max_message_bytes;
        let s = self.sessions.entry(u.id).or_default();
        if s.draft.as_ref().is_some_and(|d| now - d.at > DRAFT_SECS) {
            s.draft = None;
        }
        let Some(d) = s.draft.as_mut() else { return Ok(None) };
        if verb == "CANCEL" || verb == "STOP" {
            s.draft = None;
            return Ok(Some(self.say(vec![text::CANCELLED.get(lang).into()])));
        }
        if input != "." {
            let len = d.body.len() + 1 + input.len();
            if len > limit {
                return Ok(Some(self.say(vec![text::TOO_LONG.fill(lang, &[&len, &limit])])));
            }
            if !d.body.is_empty() {
                d.body.push(' ');
            }
            d.body.push_str(input);
            d.at = now;
            let len = d.body.len();
            return Ok(Some(self.say(vec![text::DRAFT_PART.fill(lang, &[&len, &limit])])));
        }
        let d = s.draft.take().expect("a draft is open");
        let Some(room) = self.store.room(d.room)?.filter(|_| !d.body.is_empty()) else {
            return Ok(Some(self.say(vec![text::CANCELLED.get(lang).into()])));
        };
        if !self.may_enter(u, &room)? {
            return Ok(Some(self.say(vec![text::DENIED.get(lang).into()])));
        }
        self.post(u, &room, &d.body, lang, now).map(Some)
    }

    fn post(&mut self, u: &User, room: &Room, body: &str, lang: Lang, now: i64) -> Result<Reply> {
        let limit = self.cfg.bbs.max_message_bytes;
        if room.read_only && u.level < Level::Sysop {
            return Ok(self.say(vec![text::READ_ONLY.get(lang).into()]));
        }
        let (to, body) = if room.id == MAIL {
            let Some((name, rest)) = body.split_once(char::is_whitespace) else {
                return Ok(self.say(vec![text::MAIL_USAGE.get(lang).into()]));
            };
            let Some(to) = self.store.user_by_name(name)?.filter(|t| t.level > Level::Unapproved) else {
                return Ok(self.say(vec![text::NO_USER.fill(lang, &[&name])]));
            };
            if self.store.mailbox_size(to.id)? >= self.cfg.bbs.max_mailbox as i64 {
                return Ok(self.say(vec![text::MAIL_FULL.fill(lang, &[&to.name])]));
            }
            (Some(to), rest)
        } else {
            (None, body)
        };
        let body = one_line(body);
        if body.is_empty() || body.len() > limit {
            let len = body.len();
            return Ok(self.say(vec![text::TOO_LONG.fill(lang, &[&len, &limit])]));
        }
        let id = self.store.add_message(room.id, u.id, to.as_ref().map(|t| t.id), &body, now)?;
        Ok(self.say(vec![match to {
            Some(t) => text::MAIL_SENT.fill(lang, &[&t.name]),
            None => text::POSTED.fill(lang, &[&id, &room.name]),
        }]))
    }

    fn read_new(&self, u: &User, room: &Room, head: Option<String>, lang: Lang, now: i64) -> Result<Reply> {
        let total = self.store.unread(u.id, room.id)? as usize;
        let newest = room.newest_first && room.id != MAIL;
        let page = if newest { Page::UnreadNewest } else { Page::Unread };
        let msgs = self.store.page(u.id, room.id, page, PAGE)?;
        if msgs.is_empty() {
            return Ok(self.say(vec![text::NOTHING_NEW.fill(lang, &[&room.name])]));
        }
        let tail = |n: usize| {
            (total > n).then(|| match newest {
                true => format!("{} {}", text::MORE_R.get(lang), msgs[n - 1].id - 1),
                false => text::MORE_NEW.fill(lang, &[&(total - n)]),
            })
        };
        Ok(self.show(u, head, &msgs, now, Some(newest), tail).0)
    }

    /// Commands for the room the user is in. `None` = not one of these.
    fn in_room(
        &mut self,
        u: &User,
        room: &Room,
        verb: &str,
        arg: &str,
        lang: Lang,
        now: i64,
    ) -> Result<Option<Reply>> {
        let approved = u.level > Level::Unapproved;
        let one = |b: &Bbs, p: T| Ok(Some(b.say(vec![p.get(lang).into()])));
        Ok(Some(match verb {
            "K" => {
                let mut lines = vec![text::ROOMS.get(lang).to_string()];
                for r in self.rooms_for(u)? {
                    let new = self.store.unread(u.id, r.id)?;
                    let here = if r.id == room.id { "<" } else { "" };
                    let new = if new > 0 { format!(" +{new}") } else { String::new() };
                    lines.push(format!("{} {}{new}{here}", r.id, r.name));
                }
                self.list(u.id, lines, lang)
            }
            "C" => {
                let found = match arg.parse::<i64>() {
                    Ok(n) => self.store.room(n)?,
                    Err(_) => self.store.room_by_name(arg)?,
                };
                let found = match found {
                    Some(r) if self.may_enter(u, &r)? => r,
                    // Don't reveal rooms they can't enter
                    _ => return Ok(Some(self.say(vec![text::NO_ROOM.fill(lang, &[&arg])]))),
                };
                self.enter(u, &found, lang)?
            }
            "M" if approved => {
                let mail = self.store.room(MAIL)?.expect("Mail is built in");
                self.store.set_room(u.id, MAIL)?;
                match self.store.unread(u.id, MAIL)? {
                    0 => self.enter(u, &mail, lang)?,
                    _ => self.read_new(u, &mail, None, lang, now)?,
                }
            }
            "N" => self.read_new(u, room, None, lang, now)?,
            "G" => {
                let rooms = self.rooms_for(u)?;
                let at = rooms.iter().position(|r| r.id == room.id).unwrap_or(0);
                for r in rooms[at..].iter().chain(&rooms[..at]) {
                    if self.store.unread(u.id, r.id)? > 0 {
                        self.store.set_room(u.id, r.id)?;
                        let head = (r.id != room.id).then(|| format!("[{}]", r.name));
                        return self.read_new(u, r, head, lang, now).map(Some);
                    }
                }
                return one(self, text::NOTHING_ANYWHERE);
            }
            "F" | "R" => {
                let fwd = verb == "F";
                let s = self.session(u.id, now);
                let saved = if fwd { s.forward } else { s.back };
                let start = match arg.trim_start_matches('#').parse::<i64>() {
                    Ok(n) => n,
                    Err(_) => saved
                        .filter(|(r, _)| *r == room.id)
                        .map_or(if fwd { 0 } else { i64::MAX }, |(_, id)| id),
                };
                let page = if fwd { Page::From(start) } else { Page::Back(start) };
                let msgs = self.store.page(u.id, room.id, page, PAGE + 1)?;
                if msgs.is_empty() {
                    let s = self.session(u.id, now);
                    (s.forward, s.back) = (None, None);
                    return one(self, if saved.is_some() { text::NO_MORE } else { text::EMPTY });
                }
                let page = &msgs[..msgs.len().min(PAGE as usize)];
                let hint = if fwd { text::MORE_F } else { text::MORE_R };
                let tail = |n| (msgs.len() > n).then(|| hint.get(lang).to_string());
                let (reply, n) = self.show(u, None, page, now, None, tail);
                let (first, last) = (page[0].id, page[n - 1].id);
                let s = self.session(u.id, now);
                (s.forward, s.back) = if fwd {
                    (Some((room.id, last + 1)), Some((room.id, first - 1)))
                } else {
                    (Some((room.id, first + 1)), Some((room.id, last - 1)))
                };
                reply
            }
            "S" if arg.is_empty() => {
                let msgs = self.store.page(u.id, room.id, Page::Back(i64::MAX), 15)?;
                if msgs.is_empty() {
                    return one(self, text::EMPTY);
                }
                let lines = msgs.iter().map(|m| header(u, m)).collect();
                self.list(u.id, lines, lang)
            }
            "SEARCH" | "S" => {
                if arg.chars().count() < 2 {
                    return one(self, text::SEARCH_USAGE);
                }
                let msgs = self.store.search(u.id, room.id, arg, PAGE)?;
                if msgs.is_empty() {
                    return one(self, text::NO_MATCH);
                }
                self.show(u, None, &msgs, now, None, |_| None).0
            }
            ".FF" => {
                let n = self.store.mark_all(u.id, room.id)?;
                self.say(vec![text::SKIPPED.fill(lang, &[&n])])
            }
            "E" if arg.is_empty() => {
                if room.read_only && u.level < Level::Sysop {
                    return one(self, text::READ_ONLY);
                }
                if room.id == MAIL {
                    return one(self, text::MAIL_USAGE);
                }
                let draft = Draft { room: room.id, body: String::new(), at: now };
                self.session(u.id, now).draft = Some(draft);
                return one(self, text::DRAFT);
            }
            "E" => self.post(u, room, arg, lang, now)?,
            "." => return one(self, text::POST_USAGE),
            "CANCEL" | "STOP" => return one(self, text::CANCELLED),
            "D" => {
                let id = arg.trim_start_matches('#').parse::<i64>().unwrap_or(0);
                let msg = self.store.message(u.id, room.id, id)?.filter(|m| {
                    m.author == u.id || room.id == MAIL || u.level >= Level::Aide
                });
                let Some(m) = msg else {
                    return Ok(Some(self.say(vec![text::NO_MESSAGE.fill(lang, &[&arg])])));
                };
                self.store.delete_message(id)?;
                if m.author != u.id && room.id != MAIL {
                    self.store.audit(now, &u.name, "delete-message", &format!("#{id} by {}", m.from))?;
                }
                self.say(vec![text::DELETED.fill(lang, &[&id])])
            }
            "W" if approved => {
                let people = self.store.active_since(now - 3600)?;
                let mut lines = vec![text::ONLINE.get(lang).to_string()];
                lines.extend(people.iter().map(|p| format!("{} {}", p.name, ago(now - p.last_seen))));
                self.list(u.id, lines, lang)
            }
            "U" if approved => {
                let (filter, q) = match arg.to_uppercase().as_str() {
                    "BANNED" if u.level >= Level::Aide => (UserFilter::Banned, ""),
                    "ALL" if u.level >= Level::Sysop => (UserFilter::All, ""),
                    _ => (UserFilter::Active, arg),
                };
                let people = self.store.users(q, filter, 60)?;
                if people.is_empty() {
                    return one(self, text::NOBODY);
                }
                let names: Vec<_> = people.iter().map(|p| p.name.clone()).collect();
                self.list(u.id, vec![names.join(", ")], lang)
            }
            "WHOIS" | "SEEN" if approved => {
                let Some(p) = self.store.user_by_name(arg)? else {
                    return Ok(Some(self.say(vec![text::NO_USER.fill(lang, &[&arg])])));
                };
                let shown = p.display.map(|d| format!(" ~{d}")).unwrap_or_default();
                let status = match p.status {
                    Status::Active => String::new(),
                    _ => " [banned]".into(),
                };
                let seen = text::SEEN.fill(lang, &[&ago(now - p.last_seen)]);
                self.say(vec![format!("{}{shown} ({}){status}, {seen}", p.name, p.level.name())])
            }
            "B" if approved => {
                let (force, name) = match arg.chars().next() {
                    Some(c @ ('+' | '-')) => (Some(c == '+'), arg[1..].trim()),
                    _ => (None, arg),
                };
                let found = self.store.user_by_name(name)?.filter(|p| p.id != u.id);
                let Some(p) = found else {
                    return Ok(Some(self.say(vec![text::NO_USER.fill(lang, &[&name])])));
                };
                if force.unwrap_or(!self.store.is_blocked(u.id, p.id)?) {
                    self.store.block(u.id, p.id)?;
                    self.say(vec![text::BLOCKED.fill(lang, &[&p.name])])
                } else {
                    self.say(vec![match self.store.unblock(u.id, p.id, room.id)? {
                        (0, _) => text::UNBLOCKED.fill(lang, &[&p.name]),
                        (n, first) => text::UNBLOCKED_N.fill(lang, &[&p.name, &n, &first]),
                    }])
                }
            }
            "STATS" if approved => {
                let (a, b, c) = self.store.stats()?;
                self.say(vec![text::STATS.fill(lang, &[&a, &b, &c])])
            }
            _ => return Ok(None),
        }))
    }

    fn enter(&self, u: &User, r: &Room, lang: Lang) -> Result<Reply> {
        self.store.set_room(u.id, r.id)?;
        let descr = if r.descr.is_empty() { String::new() } else { format!(" ({})", r.descr) };
        let new = self.store.unread(u.id, r.id)?;
        Ok(self.say(vec![text::ROOM_NOW.fill(lang, &[&r.name, &descr, &new])]))
    }

    /// Aide and sysop commands.
    fn moderate(
        &mut self,
        u: &User,
        room: &Room,
        verb: &str,
        arg: &str,
        lang: Lang,
        now: i64,
    ) -> Result<Option<Reply>> {
        let needs = match verb {
            "PENDING" | "V" | "BAN" | "TIMEOUT" | ".ER" | ".EU" => Level::Aide,
            "UNBAN" | ".AIDE" | ".SYSOP" | ".USER" | ".C" | ".AD" | ".DR" | ".DU" | ".PW" | "OPENACCESS"
            | "CLOSEACCESS" | "GUESTROOM" => Level::Sysop,
            _ => return Ok(None),
        };
        if u.level < needs {
            return Ok(Some(self.say(vec![text::DENIED.get(lang).into()])));
        }
        let (first, rest) = match arg.split_once(char::is_whitespace) {
            Some((a, b)) => (a, b.trim()),
            None => (arg, ""),
        };
        let one = |b: &Bbs, p: T| Ok(Some(b.say(vec![p.get(lang).into()])));

        // Commands about a person
        if matches!(
            verb,
            "V" | "BAN" | "TIMEOUT" | ".EU" | "UNBAN" | ".AIDE" | ".SYSOP" | ".USER" | ".DU" | ".PW"
        ) {
            let Some(p) = self.store.user_by_name(first)? else {
                return Ok(Some(self.say(vec![text::NO_USER.fill(lang, &[&first])])));
            };
            // Nobody acts on themselves, and aides can't act on aides or sysops
            if p.id == u.id || (u.level < Level::Sysop && p.level >= u.level) {
                return one(self, text::DENIED);
            }
            let level = |l: Level| text::NOW_LEVEL.fill(lang, &[&p.name, &l.name()]);
            let line = match verb {
                "V" => {
                    if p.level == Level::Unapproved {
                        self.store.set_level(p.id, Level::User)?;
                    }
                    level(p.level.max(Level::User))
                }
                "BAN" => {
                    self.store.set_status(p.id, Status::Banned)?;
                    text::BANNED.fill(lang, &[&p.name])
                }
                "TIMEOUT" => {
                    let Some(days) = rest.parse::<i64>().ok().filter(|d| (1..=5).contains(d)) else {
                        return one(self, text::TIMEOUT_USAGE);
                    };
                    let until = now + days * 86400;
                    // Not a way around someone else's longer ban
                    let shorter = match p.status {
                        Status::Banned => true,
                        Status::Until(t) => t > until && u.level < Level::Sysop,
                        _ => false,
                    };
                    if shorter {
                        return one(self, text::DENIED);
                    }
                    self.store.set_status(p.id, Status::Until(until))?;
                    text::BANNED.fill(lang, &[&format!("{} ({days}d)", p.name)])
                }
                "UNBAN" => {
                    self.store.set_status(p.id, Status::Active)?;
                    text::UNBANNED.fill(lang, &[&p.name])
                }
                ".EU" => {
                    let name = one_line(rest);
                    if name.is_empty() || name.chars().count() > 24 {
                        return one(self, text::PROFILE_USAGE);
                    }
                    if !self.set_display(p.id, &name)? {
                        return one(self, text::PROFILE_USAGE);
                    }
                    text::DONE.get(lang).into()
                }
                ".DU" => {
                    self.store.delete_user(p.id)?;
                    self.sessions.remove(&p.id);
                    text::DONE.get(lang).into()
                }
                ".PW" => {
                    let pw = auth::temporary();
                    self.store.set_password(p.id, &auth::hash(&pw), true)?;
                    text::TEMP_PW.fill(lang, &[&p.name, &pw])
                }
                _ => {
                    // Promotion needs an approved account
                    if p.level == Level::Unapproved {
                        return one(self, text::DENIED);
                    }
                    let l = Level::parse(&verb[1..]).expect("verb is a level name");
                    self.store.set_level(p.id, l)?;
                    level(l)
                }
            };
            self.store.audit(now, &u.name, &verb.to_lowercase(), arg)?;
            return Ok(Some(self.say(vec![line])));
        }

        let line = match verb {
            "PENDING" => {
                let people = self.store.users("", UserFilter::Pending, 60)?;
                if people.is_empty() {
                    return one(self, text::NOBODY_PENDING);
                }
                let mut lines = vec![text::PENDING_LIST.get(lang).to_string()];
                lines.extend(people.iter().map(|p| format!("{} {}", p.name, ago(now - p.created))));
                return Ok(Some(self.list(u.id, lines, lang)));
            }
            ".ER" => match self.edit_room(u, room, first, rest)? {
                true => text::DONE.get(lang).into(),
                false => text::ER_USAGE.get(lang).into(),
            },
            ".AD" => match self.say(vec![text::ANNOUNCED.get(lang).into()]) {
                Reply::Parts(p) => return Ok(Some(Reply::Advert(p))),
                other => return Ok(Some(other)),
            },
            ".C" => {
                let name = one_line(arg);
                if !room_name_ok(&name) {
                    return Ok(Some(self.say(vec![text::NO_ROOM.fill(lang, &[&name])])));
                }
                match self.store.create_room(&name, Level::User)? {
                    Some(id) => text::ROOM_MADE.fill(lang, &[&name, &id]),
                    None => return one(self, text::ROOM_EXISTS),
                }
            }
            ".DR" => {
                let found = match arg.parse::<i64>() {
                    Ok(n) => self.store.room(n)?,
                    Err(_) => self.store.room_by_name(arg)?,
                };
                let Some(r) = found else {
                    return Ok(Some(self.say(vec![text::NO_ROOM.fill(lang, &[&arg])])));
                };
                if r.id <= LAST_BUILTIN {
                    return one(self, text::ROOM_BUILTIN);
                }
                self.store.delete_room(r.id)?;
                text::DONE.get(lang).into()
            }
            "OPENACCESS" | "CLOSEACCESS" => {
                let open = verb == "OPENACCESS";
                self.store.set_meta("require_verify", if open { "0" } else { "1" })?;
                if open { text::ACCESS_OPEN } else { text::ACCESS_CLOSED }.get(lang).into()
            }
            _ => {
                let name = one_line(arg);
                let off = name.eq_ignore_ascii_case("off");
                if !off {
                    if !room_name_ok(&name) {
                        return Ok(Some(self.say(vec![text::NO_ROOM.fill(lang, &[&name])])));
                    }
                    // Never open a restricted room to unapproved people
                    match self.store.room_by_name(&name)? {
                        Some(r) if r.level > Level::User || r.id == MAIL => {
                            return one(self, text::DENIED)
                        }
                        Some(_) => {}
                        None => {
                            self.store.create_room(&name, Level::User)?;
                        }
                    }
                }
                self.store.set_meta("guest_room", if off { "" } else { &name })?;
                text::DONE.get(lang).into()
            }
        };
        self.store.audit(now, &u.name, &verb.to_lowercase(), arg)?;
        Ok(Some(self.say(vec![line])))
    }

    /// Returns false if the request makes no sense for this room.
    fn edit_room(&self, u: &User, room: &Room, field: &str, value: &str) -> Result<bool> {
        let mut r = room.clone();
        let value = one_line(value);
        // Mail, Aides and Sysop keep their access rules
        let locked = (MAIL..SYSTEM).contains(&r.id);
        match field.to_lowercase().as_str() {
            "name" if r.id > LAST_BUILTIN && room_name_ok(&value) => r.name = value,
            "desc" if value.len() <= 80 => r.descr = value,
            "level" if !locked => match Level::parse(&value) {
                Some(l) if l > Level::Unapproved && l <= u.level => r.level = l,
                _ => return Ok(false),
            },
            "ro" if !locked && (value == "on" || value == "off") => r.read_only = value == "on",
            "order" if r.id != MAIL && (value == "new" || value == "old") => {
                r.newest_first = value == "new"
            }
            _ => return Ok(false),
        }
        match self.store.save_room(&r) {
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Ok(false)
            }
            other => other.map(|_| true),
        }
    }

    /// False if the name can't be used. It is always shown with a ~ in front,
    /// so it can't pass for an account name, whatever letters it is made of.
    fn set_display(&self, id: i64, name: &str) -> Result<bool> {
        let name = name.trim_start_matches('~').trim();
        if name == "-" {
            self.store.set_display(id, None)?;
            return Ok(true);
        }
        if name.is_empty() || name.contains(text::invisible) || self.store.display_taken(id, name)? {
            return Ok(false);
        }
        self.store.set_display(id, Some(name))?;
        Ok(true)
    }

    /// Mention waiting mail when it fits in a reply we are sending anyway.
    fn mail_hint(&mut self, u: &User, mut reply: Reply, lang: Lang) -> Result<Reply> {
        if u.level == Level::Unapproved || self.store.user_by_id(u.id)?.is_some_and(|u| u.room == MAIL) {
            return Ok(reply);
        }
        let n = self.store.unread(u.id, MAIL)?;
        let max = self.cfg.tx.dm_bytes;
        let s = self.sessions.entry(u.id).or_default();
        if let Reply::Parts(parts) = &mut reply {
            if let Some(last) = parts.last_mut().filter(|_| n > s.mail_shown) {
                let hint = text::MAIL_WAIT.fill(lang, &[&n]);
                if last.text.len() + 1 + hint.len() <= max {
                    last.text.push('\n');
                    last.text.push_str(&hint);
                    s.mail_shown = n;
                }
            }
        }
        s.mail_shown = s.mail_shown.min(n);
        Ok(reply)
    }

    fn session(&mut self, user: i64, now: i64) -> &mut Session {
        // Forget people who have gone quiet, so memory stays bounded
        if self.sessions.len() > 200 {
            self.sessions.retain(|id, s| *id == user || now - s.used < DRAFT_SECS);
        }
        let s = self.sessions.entry(user).or_default();
        s.used = now;
        s
    }
}

fn room_name_ok(name: &str) -> bool {
    (1..=24).contains(&name.chars().count())
        && name.parse::<i64>().is_err()
        && !name.eq_ignore_ascii_case("off")
}

/// Sliding-window limit per key.
fn allow<K: Eq + Hash>(log: &mut HashMap<K, VecDeque<i64>>, key: K, now: i64, secs: i64, max: usize) -> bool {
    if log.len() > 500 {
        log.retain(|_, q| q.back().is_some_and(|t| now - t < secs));
    }
    let q = log.entry(key).or_default();
    while q.front().is_some_and(|t| now - t >= secs) {
        q.pop_front();
    }
    if q.len() >= max {
        return false;
    }
    q.push_back(now);
    true
}

fn who(u: &User, m: &Message) -> String {
    match &m.to {
        Some(to) if m.author == u.id => format!(">{to}"),
        _ => m.from.clone(),
    }
}

fn line(u: &User, m: &Message, now: i64) -> String {
    format!("#{} {} {}: {}", m.id, who(u, m), ago(now - m.ts), m.body)
}

fn header(u: &User, m: &Message) -> String {
    let mut s: String = m.body.chars().take(28).collect();
    if s.len() < m.body.len() {
        s.push('…');
    }
    format!("#{} {}: {s}", m.id, who(u, m))
}

/// Pack items into parts. Each part notes the last message that ended in it.
fn lay_out(items: &[(Option<i64>, String)], max: usize) -> Vec<(String, Option<i64>)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut done = None;
    for (id, line) in items {
        for piece in text::split(line, max) {
            if !cur.is_empty() && cur.len() + 1 + piece.len() > max {
                out.push((std::mem::take(&mut cur), done.take()));
            }
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(piece);
        }
        done = id.or(done);
    }
    if !cur.is_empty() {
        out.push((cur, done));
    }
    out
}
