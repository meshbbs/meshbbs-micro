//! SQLite storage for accounts, rooms and messages.

use crate::proto::companion::PubKey;
use crate::text::one_line;
use rusqlite::functions::FunctionFlags;
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::Path;

pub type Result<T> = rusqlite::Result<T>;

pub const LOBBY: i64 = 1;
pub const MAIL: i64 = 2;
pub const SYSTEM: i64 = 5;
/// Rooms up to this number are built in and can't be deleted.
pub const LAST_BUILTIN: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Unapproved = 0,
    User = 10,
    Aide = 50,
    Sysop = 100,
}

impl Level {
    pub fn from_i64(n: i64) -> Level {
        match n {
            100.. => Level::Sysop,
            50.. => Level::Aide,
            10.. => Level::User,
            _ => Level::Unapproved,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Level::Unapproved => "unapproved",
            Level::User => "user",
            Level::Aide => "aide",
            Level::Sysop => "sysop",
        }
    }
    pub fn parse(s: &str) -> Option<Level> {
        [Level::Unapproved, Level::User, Level::Aide, Level::Sysop]
            .into_iter()
            .find(|l| l.name().eq_ignore_ascii_case(s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Active,
    Banned,
    /// Suspended until this time.
    Until(i64),
    Deleted,
}

#[derive(Debug, Clone)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub display: Option<String>,
    pub level: Level,
    pub status: Status,
    pub lang: Option<String>,
    pub room: i64,
    pub created: i64,
    pub last_seen: i64,
    pub has_password: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub id: i64,
    pub name: String,
    pub descr: String,
    pub level: Level,
    pub read_only: bool,
    pub newest_first: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: i64,
    pub room: i64,
    pub author: i64,
    pub from: String,
    pub to: Option<String>,
    pub body: String,
    pub ts: i64,
}

#[derive(Debug, Clone, Copy)]
pub enum Page {
    /// Unread messages from other people, oldest first.
    Unread,
    /// The same, newest first.
    UnreadNewest,
    /// From this message number on, oldest first.
    From(i64),
    /// From this message number back, newest first.
    Back(i64),
}

pub struct Store {
    db: Connection,
}

const SCHEMA: &[&str] = &["
CREATE TABLE users(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE, display TEXT,
  level INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, until INTEGER NOT NULL DEFAULT 0,
  password TEXT, must_change INTEGER NOT NULL DEFAULT 0, lang TEXT,
  room INTEGER NOT NULL DEFAULT 1, created INTEGER NOT NULL, last_seen INTEGER NOT NULL);
CREATE TABLE keys(
  pubkey BLOB PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  linked INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX keys_user ON keys(user_id);
CREATE TABLE rooms(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, folded TEXT NOT NULL UNIQUE,
  descr TEXT NOT NULL DEFAULT '', level INTEGER NOT NULL,
  read_only INTEGER NOT NULL DEFAULT 0, newest_first INTEGER NOT NULL DEFAULT 0);
CREATE TABLE messages(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
  author_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  to_id INTEGER REFERENCES users(id) ON DELETE CASCADE,
  body TEXT NOT NULL, ts INTEGER NOT NULL);
CREATE INDEX messages_room ON messages(room_id, id);
CREATE INDEX messages_to ON messages(to_id, id) WHERE to_id IS NOT NULL;
CREATE INDEX messages_author ON messages(author_id);
CREATE TABLE marks(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
  last_id INTEGER NOT NULL, PRIMARY KEY(user_id, room_id)) WITHOUT ROWID;
CREATE TABLE blocks(
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  blocked_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  since INTEGER NOT NULL, PRIMARY KEY(user_id, blocked_id)) WITHOUT ROWID;
CREATE TABLE audit(
  id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, actor TEXT NOT NULL,
  action TEXT NOT NULL, target TEXT NOT NULL);
CREATE TABLE meta(k TEXT PRIMARY KEY, v TEXT NOT NULL) WITHOUT ROWID;
INSERT INTO users(id, name, level, status, created, last_seen) VALUES(1, 'bbs', 0, 3, 0, 0);
INSERT INTO rooms(id, name, folded, level, read_only) VALUES
  (1, 'Lobby', 'lobby', 10, 0), (2, 'Mail', 'mail', 10, 0), (3, 'Aides', 'aides', 50, 0),
  (4, 'Sysop', 'sysop', 100, 0), (5, 'System', 'system', 100, 1);
"];

/// The account system notices come from.
pub const BBS_USER: i64 = 1;

const USER: &str = "SELECT id, name, display, level, status, until, lang, room, created, last_seen,
  password IS NOT NULL FROM users u";
const ROOM: &str = "SELECT id, name, descr, level, read_only, newest_first FROM rooms";
const MESSAGE: &str = "SELECT m.id, m.room_id, m.author_id, COALESCE('~' || a.display, a.name), t.name,
  m.body, m.ts FROM messages m JOIN users a ON a.id = m.author_id
  LEFT JOIN users t ON t.id = m.to_id";
/// What user ?1 may see in room ?2: mail only if it is theirs, nobody they blocked.
const VISIBLE: &str = "m.room_id = ?2 AND (m.to_id IS NULL OR m.to_id = ?1 OR m.author_id = ?1)
  AND m.author_id NOT IN (SELECT blocked_id FROM blocks WHERE user_id = ?1)";
/// Unread also skips your own messages.
const UNREAD: &str = "m.author_id <> ?1 AND m.id > COALESCE(
  (SELECT last_id FROM marks WHERE user_id = ?1 AND room_id = ?2), 0)";

fn user(r: &Row) -> Result<User> {
    let status = match r.get::<_, i64>(4)? {
        0 => Status::Active,
        1 => Status::Banned,
        2 => Status::Until(r.get(5)?),
        _ => Status::Deleted,
    };
    Ok(User {
        id: r.get(0)?,
        name: r.get(1)?,
        display: r.get(2)?,
        level: Level::from_i64(r.get(3)?),
        status,
        lang: r.get(6)?,
        room: r.get(7)?,
        created: r.get(8)?,
        last_seen: r.get(9)?,
        has_password: r.get(10)?,
    })
}

fn room(r: &Row) -> Result<Room> {
    Ok(Room {
        id: r.get(0)?,
        name: r.get(1)?,
        descr: r.get(2)?,
        level: Level::from_i64(r.get(3)?),
        read_only: r.get(4)?,
        newest_first: r.get(5)?,
    })
}

fn message(r: &Row) -> Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        room: r.get(1)?,
        author: r.get(2)?,
        from: r.get(3)?,
        to: r.get(4)?,
        body: r.get(5)?,
        ts: r.get(6)?,
    })
}

/// Small caches: this has to share a Pi Zero with everything else.
pub fn tune(db: &Connection) -> Result<()> {
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-512;
         PRAGMA foreign_keys=ON; PRAGMA busy_timeout=3000; PRAGMA secure_delete=ON;
         PRAGMA wal_autocheckpoint=250; PRAGMA journal_size_limit=1048576;",
    )
}

/// Apply schema steps newer than the file's version, each in a transaction.
pub fn migrate(db: &mut Connection, steps: &[&str]) -> Result<()> {
    let done: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for (i, sql) in steps.iter().enumerate().skip(done as usize) {
        let tx = db.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let s = Store::init(Connection::open(path)?)?;
        // What someone was told is posted must survive a power cut
        s.db.pragma_update(None, "synchronous", "FULL")?;
        Ok(s)
    }

    pub fn open_memory() -> Result<Store> {
        Store::init(Connection::open_in_memory()?)
    }

    fn init(mut db: Connection) -> Result<Store> {
        tune(&db)?;
        migrate(&mut db, SCHEMA)?;
        // SQLite only folds ASCII case; this also matches Ł with ł.
        db.create_scalar_function(
            "fold",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |c| Ok(c.get::<String>(0)?.to_lowercase()),
        )?;
        Ok(Store { db })
    }

    // Accounts

    pub fn user_by_key(&self, key: &PubKey) -> Result<Option<User>> {
        self.db
            .prepare_cached(&format!("{USER} JOIN keys k ON k.user_id = u.id WHERE k.pubkey = ?1"))?
            .query_row([&key[..]], user)
            .optional()
    }

    /// Looks up a live account by name. Deleted accounts are not returned.
    pub fn user_by_name(&self, name: &str) -> Result<Option<User>> {
        self.db
            .prepare_cached(&format!("{USER} WHERE name = ?1 AND status <> 3"))?
            .query_row([name.trim_start_matches('@')], user)
            .optional()
    }

    pub fn user_by_id(&self, id: i64) -> Result<Option<User>> {
        self.db.prepare_cached(&format!("{USER} WHERE id = ?1"))?.query_row([id], user).optional()
    }

    /// True if the name was ever used, including by a deleted account.
    pub fn name_taken(&self, name: &str) -> Result<bool> {
        self.db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE name = ?1)", [name], |r| r.get(0))
    }

    /// True if the name is or was someone else's, as an account or as shown.
    pub fn display_taken(&self, id: i64, name: &str) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id <> ?1 AND fold(?2) IN (fold(name), fold(COALESCE(display, ''))))",
            params![id, name],
            |r| r.get(0),
        )
    }

    pub fn create_user(&self, name: &str, level: Level, now: i64) -> Result<i64> {
        self.db.execute(
            "INSERT INTO users(name, level, created, last_seen) VALUES(?1, ?2, ?3, ?3)",
            params![name, level as i64, now],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn link_key(&self, key: &PubKey, user: i64, now: i64) -> Result<()> {
        self.db.execute(
            "INSERT INTO keys VALUES(?1, ?2, ?3)
             ON CONFLICT(pubkey) DO UPDATE SET user_id = ?2, linked = ?3",
            params![&key[..], user, now],
        )?;
        Ok(())
    }

    pub fn unlink_key(&self, key: &PubKey) -> Result<()> {
        self.db.execute("DELETE FROM keys WHERE pubkey = ?1", [&key[..]])?;
        Ok(())
    }

    pub fn touch(&self, id: i64, now: i64) -> Result<()> {
        self.db
            .prepare_cached("UPDATE users SET last_seen = ?2 WHERE id = ?1")?
            .execute([id, now])?;
        Ok(())
    }

    fn set(&self, id: i64, column: &str, v: &dyn rusqlite::ToSql) -> Result<()> {
        self.db.execute(&format!("UPDATE users SET {column} = ?2 WHERE id = ?1"), params![id, v])?;
        Ok(())
    }
    pub fn set_level(&self, id: i64, l: Level) -> Result<()> {
        self.set(id, "level", &(l as i64))
    }
    pub fn set_display(&self, id: i64, d: Option<&str>) -> Result<()> {
        self.set(id, "display", &d)
    }
    pub fn set_lang(&self, id: i64, l: &str) -> Result<()> {
        self.set(id, "lang", &l)
    }
    pub fn set_room(&self, id: i64, room: i64) -> Result<()> {
        self.set(id, "room", &room)
    }

    pub fn set_status(&self, id: i64, s: Status) -> Result<()> {
        let (code, until) = match s {
            Status::Active => (0, 0),
            Status::Banned => (1, 0),
            Status::Until(t) => (2, t),
            Status::Deleted => (3, 0),
        };
        self.db.execute(
            "UPDATE users SET status = ?2, until = ?3 WHERE id = ?1",
            params![id, code, until],
        )?;
        Ok(())
    }

    pub fn set_password(&self, id: i64, hash: &str, must_change: bool) -> Result<()> {
        self.db.execute(
            "UPDATE users SET password = ?2, must_change = ?3 WHERE id = ?1",
            params![id, hash, must_change],
        )?;
        Ok(())
    }

    /// Password hash, and whether it is a temporary one.
    pub fn password(&self, id: i64) -> Result<Option<(String, bool)>> {
        self.db
            .query_row(
                "SELECT password, must_change FROM users WHERE id = ?1 AND password IS NOT NULL",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
    }

    /// Close an account. The name stays reserved and room posts stay readable;
    /// mail, linked devices, password, blocks and marks are erased.
    pub fn delete_user(&mut self, id: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM messages WHERE room_id = 2 AND (author_id = ?1 OR to_id = ?1)", [id])?;
        tx.execute("DELETE FROM keys WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM marks WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM blocks WHERE user_id = ?1 OR blocked_id = ?1", [id])?;
        tx.execute(
            "UPDATE users SET status = 3, level = 0, password = NULL, display = NULL WHERE id = ?1",
            [id],
        )?;
        tx.commit()
    }

    /// Accounts matching a filter, most recently active first.
    pub fn users(&self, like: &str, filter: UserFilter, limit: i64) -> Result<Vec<User>> {
        let cond = match filter {
            UserFilter::Active => "status = 0 AND level > 0",
            UserFilter::Pending => "status = 0 AND level = 0",
            UserFilter::Banned => "status IN (1, 2)",
            UserFilter::All => "id > 1",
        };
        self.db
            .prepare(&format!(
                "{USER} WHERE {cond} AND instr(fold(name), fold(?1)) > 0
                 ORDER BY last_seen DESC, id DESC LIMIT ?2"
            ))?
            .query_map(params![like, limit], user)?
            .collect()
    }

    pub fn active_since(&self, t: i64) -> Result<Vec<User>> {
        self.db
            .prepare(&format!(
                "{USER} WHERE status = 0 AND level > 0 AND last_seen >= ?1
                 ORDER BY last_seen DESC LIMIT 30"
            ))?
            .query_map([t], user)?
            .collect()
    }

    // Rooms

    /// Rooms this level may enter, in number order.
    pub fn rooms(&self, level: Level) -> Result<Vec<Room>> {
        self.db
            .prepare_cached(&format!("{ROOM} WHERE level <= ?1 ORDER BY id"))?
            .query_map([level as i64], room)?
            .collect()
    }

    pub fn room(&self, id: i64) -> Result<Option<Room>> {
        self.db.prepare_cached(&format!("{ROOM} WHERE id = ?1"))?.query_row([id], room).optional()
    }

    pub fn room_by_name(&self, name: &str) -> Result<Option<Room>> {
        self.db
            .query_row(&format!("{ROOM} WHERE folded = ?1"), [name.to_lowercase()], room)
            .optional()
    }

    /// Returns `None` if the name is taken.
    pub fn create_room(&self, name: &str, level: Level) -> Result<Option<i64>> {
        let n = self.db.execute(
            "INSERT OR IGNORE INTO rooms(name, folded, level) VALUES(?1, ?2, ?3)",
            params![name, name.to_lowercase(), level as i64],
        )?;
        Ok((n > 0).then(|| self.db.last_insert_rowid()))
    }

    /// Saves every field. Fails with a constraint error if the name is taken.
    pub fn save_room(&self, r: &Room) -> Result<()> {
        self.db.execute(
            "UPDATE rooms SET name = ?2, folded = ?3, descr = ?4, level = ?5, read_only = ?6,
             newest_first = ?7 WHERE id = ?1",
            params![
                r.id,
                r.name,
                r.name.to_lowercase(),
                r.descr,
                r.level as i64,
                r.read_only,
                r.newest_first
            ],
        )?;
        Ok(())
    }

    /// Deletes the room and everything in it. Anyone inside moves to the Lobby.
    pub fn delete_room(&mut self, id: i64) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute("UPDATE users SET room = 1 WHERE room = ?1", [id])?;
        tx.execute("DELETE FROM rooms WHERE id = ?1", [id])?;
        tx.commit()
    }

    // Messages

    pub fn add_message(
        &self,
        room: i64,
        author: i64,
        to: Option<i64>,
        body: &str,
        now: i64,
    ) -> Result<i64> {
        self.db
            .prepare_cached(
                "INSERT INTO messages(room_id, author_id, to_id, body, ts) VALUES(?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![room, author, to, body, now])?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn page(&self, user: i64, room: i64, page: Page, limit: i64) -> Result<Vec<Message>> {
        let (cond, order, at) = match page {
            Page::Unread => (UNREAD, "ASC", 0),
            Page::UnreadNewest => (UNREAD, "DESC", 0),
            Page::From(id) => ("m.id >= ?4", "ASC", id),
            Page::Back(id) => ("m.id <= ?4", "DESC", id),
        };
        self.db
            .prepare_cached(&format!(
                "{MESSAGE} WHERE {VISIBLE} AND {cond} AND ?4 = ?4 ORDER BY m.id {order} LIMIT ?3"
            ))?
            .query_map([user, room, limit, at], message)?
            .collect()
    }

    pub fn unread(&self, user: i64, room: i64) -> Result<i64> {
        self.db
            .prepare_cached(&format!(
                "SELECT COUNT(*) FROM messages m WHERE {VISIBLE} AND {UNREAD}"
            ))?
            .query_row([user, room], |r| r.get(0))
    }

    /// Moves the reading position forward. It never moves back.
    pub fn mark_read(&self, user: i64, room: i64, id: i64) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO marks VALUES(?1, ?2, ?3) ON CONFLICT(user_id, room_id)
                 DO UPDATE SET last_id = MAX(last_id, ?3)",
            )?
            .execute([user, room, id])?;
        Ok(())
    }

    /// Marks everything in a room as read. Returns how many were skipped.
    pub fn mark_all(&self, user: i64, room: i64) -> Result<i64> {
        let n = self.unread(user, room)?;
        let last: Option<i64> = self.db.query_row(
            &format!("SELECT MAX(m.id) FROM messages m WHERE {VISIBLE}"),
            [user, room],
            |r| r.get(0),
        )?;
        if let Some(id) = last {
            self.mark_read(user, room, id)?;
        }
        Ok(n)
    }

    /// One message, if this user may see it in this room.
    pub fn message(&self, user: i64, room: i64, id: i64) -> Result<Option<Message>> {
        self.db
            .query_row(&format!("{MESSAGE} WHERE {VISIBLE} AND m.id = ?3"), [user, room, id], message)
            .optional()
    }

    pub fn delete_message(&self, id: i64) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM messages WHERE id = ?1", [id])? > 0)
    }

    pub fn search(&self, user: i64, room: i64, text: &str, limit: i64) -> Result<Vec<Message>> {
        self.db
            .prepare(&format!(
                "{MESSAGE} WHERE {VISIBLE} AND instr(fold(m.body), fold(?3)) > 0
                 ORDER BY m.id DESC LIMIT ?4"
            ))?
            .query_map(params![user, room, text, limit], message)?
            .collect()
    }

    pub fn mailbox_size(&self, user: i64) -> Result<i64> {
        self.db.query_row("SELECT COUNT(*) FROM messages WHERE to_id = ?1", [user], |r| r.get(0))
    }

    /// Replaces the last notice, so notices never fill someone's mailbox.
    pub fn notify(&self, to: i64, text: &str, now: i64) -> Result<()> {
        self.db.execute("DELETE FROM messages WHERE to_id = ?1 AND author_id = ?2", [to, BBS_USER])?;
        self.add_message(MAIL, BBS_USER, Some(to), text, now)?;
        Ok(())
    }

    // Blocks

    pub fn is_blocked(&self, user: i64, other: i64) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM blocks WHERE user_id = ?1 AND blocked_id = ?2)",
            [user, other],
            |r| r.get(0),
        )
    }

    pub fn block(&self, user: i64, other: i64) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO blocks SELECT ?1, ?2, COALESCE(MAX(id), 0) FROM messages",
            [user, other],
        )?;
        Ok(())
    }

    /// Lifts a block. Returns how many messages in `room` went by unseen
    /// because of it, and the number of the first one.
    pub fn unblock(&self, user: i64, other: i64, room: i64) -> Result<(i64, i64)> {
        let hidden = self.db.query_row(
            "SELECT COUNT(*), COALESCE(MIN(m.id), 0) FROM messages m
             JOIN blocks b ON b.user_id = ?1 AND b.blocked_id = ?2
             WHERE m.author_id = ?2 AND m.room_id = ?3 AND m.id > b.since
               AND (m.to_id IS NULL OR m.to_id = ?1)
               AND m.id <= COALESCE((SELECT last_id FROM marks WHERE user_id = ?1 AND room_id = ?3), 0)",
            [user, other, room],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        self.db
            .execute("DELETE FROM blocks WHERE user_id = ?1 AND blocked_id = ?2", [user, other])?;
        Ok(hidden)
    }

    // Everything else

    /// Shown in a terminal later, so nothing in it may act on one.
    pub fn audit(&self, now: i64, actor: &str, action: &str, target: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO audit(ts, actor, action, target) VALUES(?1, ?2, ?3, ?4)",
            params![now, one_line(actor), action, one_line(target)],
        )?;
        Ok(())
    }

    /// Newest entries first: time, who, what, to whom.
    pub fn audit_log(&self, limit: i64) -> Result<Vec<(i64, String, String, String)>> {
        self.db
            .prepare("SELECT ts, actor, action, target FROM audit ORDER BY id DESC LIMIT ?1")?
            .query_map([limit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect()
    }

    pub fn meta(&self, k: &str) -> Result<Option<String>> {
        self.db.query_row("SELECT v FROM meta WHERE k = ?1", [k], |r| r.get(0)).optional()
    }

    pub fn set_meta(&self, k: &str, v: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO meta VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = ?2",
            [k, v],
        )?;
        Ok(())
    }

    /// Accounts, rooms and room messages. Mail is not counted.
    pub fn stats(&self) -> Result<(i64, i64, i64)> {
        self.db.query_row(
            "SELECT (SELECT COUNT(*) FROM users WHERE status <> 3),
                    (SELECT COUNT(*) FROM rooms),
                    (SELECT COUNT(*) FROM messages WHERE room_id <> 2)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    }

    /// How many people used the BBS since then.
    pub fn count_active(&self, since: i64) -> Result<i64> {
        self.db.query_row(
            "SELECT COUNT(*) FROM users WHERE status <> 3 AND last_seen >= ?1",
            [since],
            |r| r.get(0),
        )
    }

    /// Writes a consistent copy while the BBS keeps running.
    pub fn backup(&self, to: &Path) -> Result<()> {
        self.db.execute("VACUUM INTO ?1", [to.to_string_lossy()])?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UserFilter {
    Active,
    Pending,
    Banned,
    All,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Store, i64, i64, i64) {
        let s = Store::open_memory().unwrap();
        let a = s.create_user("alice", Level::User, 1).unwrap();
        let b = s.create_user("bob", Level::User, 1).unwrap();
        let c = s.create_user("carol", Level::User, 1).unwrap();
        (s, a, b, c)
    }

    fn ids(v: Vec<Message>) -> Vec<i64> {
        v.into_iter().map(|m| m.id).collect()
    }

    #[test]
    fn unread_skips_own_posts_and_marks_never_go_back() {
        let (s, a, b, _) = setup();
        let m1 = s.add_message(LOBBY, a, None, "one", 1).unwrap();
        let m2 = s.add_message(LOBBY, b, None, "two", 2).unwrap();
        let m3 = s.add_message(LOBBY, b, None, "three", 3).unwrap();
        assert_eq!(ids(s.page(a, LOBBY, Page::Unread, 9).unwrap()), [m2, m3]);
        assert_eq!(ids(s.page(a, LOBBY, Page::UnreadNewest, 9).unwrap()), [m3, m2]);
        assert_eq!(ids(s.page(a, LOBBY, Page::From(m1), 2).unwrap()), [m1, m2]);
        assert_eq!(ids(s.page(a, LOBBY, Page::Back(m2), 9).unwrap()), [m2, m1]);
        s.mark_read(a, LOBBY, m3).unwrap();
        s.mark_read(a, LOBBY, m2).unwrap();
        assert_eq!(s.unread(a, LOBBY).unwrap(), 0);
    }

    #[test]
    fn mail_is_only_visible_to_its_two_people() {
        let (s, a, b, c) = setup();
        let id = s.add_message(MAIL, a, Some(b), "psst", 1).unwrap();
        assert!(s.message(a, MAIL, id).unwrap().is_some());
        assert_eq!(s.unread(b, MAIL).unwrap(), 1);
        assert!(s.message(c, MAIL, id).unwrap().is_none());
        assert!(s.search(c, MAIL, "psst", 9).unwrap().is_empty());
        assert!(s.page(c, MAIL, Page::From(0), 9).unwrap().is_empty());
        assert!(s.message(b, LOBBY, id).unwrap().is_none());
    }

    #[test]
    fn unblocking_reports_what_was_hidden() {
        let (s, a, b, c) = setup();
        s.add_message(LOBBY, b, None, "before", 1).unwrap();
        s.block(a, b).unwrap();
        let hidden = s.add_message(LOBBY, b, None, "during", 2).unwrap();
        s.add_message(LOBBY, c, None, "other", 3).unwrap();
        assert_eq!(s.unread(a, LOBBY).unwrap(), 1);
        s.mark_all(a, LOBBY).unwrap();
        assert_eq!(s.unblock(a, b, LOBBY).unwrap(), (1, hidden));
        assert!(!s.is_blocked(a, b).unwrap());
    }

    #[test]
    fn deleting_an_account_erases_its_mail_but_keeps_the_name() {
        let (mut s, a, b, _) = setup();
        s.link_key(&[1; 32], a, 1).unwrap();
        s.add_message(MAIL, a, Some(b), "secret", 1).unwrap();
        s.add_message(LOBBY, a, None, "public", 1).unwrap();
        s.delete_user(a).unwrap();
        let left: i64 = s.db.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1);
        assert!(s.user_by_key(&[1; 32]).unwrap().is_none());
        assert!(s.user_by_name("alice").unwrap().is_none());
        assert!(s.name_taken("ALICE").unwrap());
    }

    #[test]
    fn polish_letters_match_in_any_case() {
        let (s, a, ..) = setup();
        s.add_message(LOBBY, a, None, "Spotkanie w ŁODZI", 1).unwrap();
        assert_eq!(s.search(a, LOBBY, "łodzi", 9).unwrap().len(), 1);
        s.create_room("Żeglarze", Level::User).unwrap().unwrap();
        assert!(s.room_by_name("żEGLARZE").unwrap().is_some());
        assert!(s.create_room("żeglarze", Level::User).unwrap().is_none());
    }

    #[test]
    fn deleting_a_room_removes_its_messages_and_moves_people() {
        let (mut s, a, ..) = setup();
        let r = s.create_room("Net", Level::User).unwrap().unwrap();
        s.add_message(r, a, None, "x", 1).unwrap();
        s.set_room(a, r).unwrap();
        s.delete_room(r).unwrap();
        assert_eq!(s.user_by_name("alice").unwrap().unwrap().room, LOBBY);
        assert_eq!(s.stats().unwrap(), (3, 5, 0));
    }
}
