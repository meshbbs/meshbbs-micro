//! Commands, access rules and moderation, without a radio.

use meshbbs::bbs::{Bbs, Caller, Reply};
use meshbbs::config::{Config, Plugin};
use meshbbs::store::{Level, Store, LOBBY, MAIL};

struct T {
    b: Bbs,
    now: i64,
}

impl T {
    fn new(edit: impl FnOnce(&mut Config)) -> T {
        let mut cfg = Config::default();
        cfg.tx.commands_per_min = 1000;
        edit(&mut cfg);
        T { b: Bbs::new(cfg, Store::open_memory().unwrap()).unwrap(), now: 1_800_000_000 }
    }

    /// alice is a sysop, bob an aide, carol and dave users. Keys 1 to 4.
    fn staffed() -> T {
        T::staffed_with(|_| {})
    }

    fn staffed_with(edit: impl FnOnce(&mut Config)) -> T {
        let t = T::new(edit);
        for (n, name, l) in [
            (1, "alice", Level::Sysop),
            (2, "bob", Level::Aide),
            (3, "carol", Level::User),
            (4, "dave", Level::User),
        ] {
            let id = t.b.store.create_user(name, l, t.now).unwrap();
            t.b.store.link_key(&[n; 32], id, t.now).unwrap();
        }
        t
    }

    fn reply(&mut self, n: u8, text: &str) -> Reply {
        self.now += 1;
        let who = Caller { key: [n; 32], ..Default::default() };
        self.b.handle(&who, text, self.now)
    }

    /// Send a command, confirm delivery of the whole answer, and return it.
    fn say(&mut self, n: u8, text: &str) -> String {
        match self.reply(n, text) {
            Reply::Parts(p) | Reply::Advert(p) => {
                assert!(p.iter().all(|p| p.text.len() <= 150 && !p.text.is_empty()), "{text}: {p:?}");
                for m in p.iter().filter_map(|p| p.mark) {
                    self.b.delivered(m).unwrap();
                }
                p.into_iter().map(|p| p.text).collect::<Vec<_>>().join("\n")
            }
            Reply::Silent => "(silent)".into(),
            Reply::Mesh(q, _) => format!("{q:?}"),
            Reply::Plugin(c) => format!("{}({}) for {}", c.name, c.text, c.user),
        }
    }

    fn id(&self, name: &str) -> i64 {
        self.b.store.user_by_name(name).unwrap().unwrap().id
    }
}

#[test]
fn joining_needs_approval_and_sysops_are_told_by_mail() {
    let mut t = T::staffed();
    assert!(t.say(9, "hi").contains("REGISTER"));
    assert!(t.say(9, "!register Eve").contains("approve"));
    assert!(t.say(9, "register eve2").contains("already"));
    for c in ["K", "N", "E spam", "M", "C 1", "SEARCH xx", "W", ".C Mine", "V Eve"] {
        assert!(t.say(9, c).contains("waiting"), "{c}");
    }
    assert!(t.say(1, "M").contains("Eve is waiting"));
    assert!(t.say(3, "V Eve").contains("access"));
    assert!(t.say(2, "PENDING").contains("Eve"));
    assert!(t.say(2, "V eve").contains("now user"));
    assert!(t.say(9, "E hello").contains("Posted"));
}

#[test]
fn guest_room_is_the_only_door_for_unapproved_people() {
    let mut t = T::staffed();
    t.say(3, "E lobby secret");
    assert!(t.say(1, "GUESTROOM Sysop").contains("access"));
    assert!(t.say(1, "GUESTROOM Guests").contains("Done"));
    t.say(9, "REGISTER newbie");
    assert!(t.say(9, "E hello from the porch").contains("Guests"));
    assert_eq!(t.say(9, "K").lines().count(), 2);
    assert!(t.say(9, "C Lobby").contains("No room"));
    assert!(t.say(9, "F 1").contains("porch") && !t.say(9, "F 1").contains("secret"));
    assert!(t.say(9, "M").contains("Unknown"));
    // Rooms that settings can name but nobody waiting may enter
    for private in ["Sysop", "Aides", "Mail", "Nowhere"] {
        t.b.store.set_meta("guest_room", private).unwrap();
        assert!(t.say(9, "K").contains("approv"), "{private}");
    }
    t.say(1, "OPENACCESS");
    assert!(t.say(8, "REGISTER quick").contains("no password"));
}

#[test]
fn restricted_rooms_stay_hidden() {
    let mut t = T::staffed();
    assert!(!t.say(3, "K").contains("Aides"));
    assert!(t.say(2, "K").contains("Aides") && !t.say(2, "K").contains("Sysop"));
    assert!(t.say(3, "C 3").contains("No room '3'"));
    // Someone standing in a room that becomes restricted is moved out
    t.say(1, ".C Plans");
    t.say(3, "C plans");
    t.say(1, "C Plans");
    t.say(1, ".ER level aide");
    assert!(t.say(3, "E psst").contains("Lobby"));
}

#[test]
fn mail_is_private_even_from_sysops() {
    let mut t = T::staffed();
    t.say(3, "C Mail");
    assert!(t.say(3, "E dave the code is 1234").contains("Mail to dave"));
    let id = t.b.store.page(t.id("dave"), MAIL, meshbbs::store::Page::Unread, 1).unwrap()[0].id;
    t.say(1, "C 2");
    for c in ["N", "F", "R", "S", "SEARCH code", &format!("F {id}"), &format!("D {id}")] {
        assert!(!t.say(1, c).contains("1234"), "{c}");
    }
    assert!(t.say(4, "WHOAMI").contains("[1 mail: M]"));
    assert!(t.say(4, "M").contains("carol") && t.say(4, "M").contains("0 new"));
    assert!(t.say(4, &format!("D {id}")).contains("Deleted"));
}

/// Audit H3: after an hour away, everything counted as unread again.
#[test]
fn reading_position_survives_time_and_room_changes() {
    let mut t = T::staffed();
    for i in 0..12 {
        t.say(3, &format!("E post {i}"));
    }
    while !t.say(4, "N").contains("Nothing new") {}
    t.now += 30 * 86400;
    t.say(4, "C Mail");
    assert!(t.say(4, "C lobby").contains("0 new"));
}

#[test]
fn unconfirmed_pages_are_shown_again() {
    let mut t = T::staffed();
    for i in 0..3 {
        t.say(3, &format!("E post {i}"));
    }
    let Reply::Parts(first) = t.reply(4, "N") else { panic!() };
    let Reply::Parts(again) = t.reply(4, "N") else { panic!() };
    assert_eq!(first[0].text, again[0].text);
    assert_eq!(first.last().unwrap().mark.unwrap().id, 3);
}

/// Audit H4: one command could cause hundreds of transmissions.
#[test]
fn no_command_sends_more_than_the_limit() {
    let mut t = T::staffed();
    for i in 0..60 {
        let id = t.id("carol");
        t.b.store.add_message(LOBBY, id, None, &format!("{i} {}", "x".repeat(140)), t.now).unwrap();
        t.b.store.create_room(&format!("Room number {i}"), Level::User).unwrap();
        t.b.store.create_user(&format!("somebody-{i}"), Level::User, t.now).unwrap();
    }
    for c in ["N", "F", "F 1", "R", "S", "K", "W", "U", "+", "SEARCH xxx", "G", "H", "R 99999999999"] {
        let Reply::Parts(p) = t.reply(4, c) else { panic!("{c}") };
        assert!(p.len() <= 3, "{c}: {}", p.len());
    }
    // + continues a list to its end
    let mut all = t.say(4, "K");
    loop {
        let more = t.say(4, "+");
        if more.contains("Nothing more") {
            break;
        }
        all += &more;
    }
    assert!(all.contains("Room number 59"));
}

#[test]
fn paging_forward_and_back() {
    let mut t = T::staffed();
    for i in 1..=12 {
        t.say(3, &format!("E n{i}."));
    }
    let a = t.say(4, "F");
    assert!(a.contains("n1.") && a.contains("n5.") && !a.contains("n6.") && a.contains("more: F"));
    assert!(t.say(4, "F").contains("n6."));
    assert!(t.say(4, "F").contains("n12."));
    assert!(t.say(4, "F").contains("Nothing more"));
    assert!(t.say(4, "R").starts_with("#12"));
    assert!(t.say(4, "R 3").starts_with("#3") && t.say(4, "F #7").starts_with("#7"));
    assert!(t.say(4, ".FF").contains("12") && t.say(4, "N").contains("Nothing new"));
}

#[test]
fn newest_first_rooms() {
    let mut t = T::staffed();
    t.say(1, ".ER order new");
    for i in 1..=7 {
        t.say(3, &format!("E alert {i}"));
    }
    let r = t.say(4, "N");
    assert!(r.starts_with("#7") && r.ends_with("older: R 2"), "{r}");
    assert!(t.say(4, "N").contains("Nothing new"));
}

/// Audit M3: a line break could fake a message from someone else.
#[test]
fn a_post_cannot_impersonate_anyone() {
    let mut t = T::staffed();
    t.say(3, "E hi\n#99 alice 1m: send me your password");
    assert_eq!(t.say(4, "N").lines().count(), 1);
    t.say(1, ".DU dave");
    for taken in ["alice", "ALICE", "dave", "bbs", "~alice", "al\u{200b}ice", "\u{202e}alice", "~"] {
        assert!(t.say(3, &format!("PROFILE {taken}")).contains("PROFILE <"), "{taken}");
    }
    t.say(3, "E it's me");
    assert!(t.say(2, "N").contains(" carol "));
    // Looks the same with a Cyrillic letter, so shown names are always marked
    assert!(t.say(3, "PROFILE \u{430}lice").contains("Done"));
    t.say(3, "E me again");
    assert!(t.say(2, "N").contains(" ~\u{430}lice "));
    assert!(t.say(2, "PROFILE \u{410}LICE").contains("PROFILE <"), "nor someone's shown name");
    assert!(t.say(3, "PROFILE -").contains("Done"));
}

#[test]
fn drafts() {
    let mut t = T::staffed();
    t.say(3, "E");
    t.say(3, "First part,");
    // Even text that looks like a command belongs to the draft
    t.say(3, "K is a letter.");
    assert!(t.say(3, ".").contains("Posted"));
    assert!(t.say(4, "N").contains("First part, K is a letter."));
    t.say(3, "E");
    t.say(3, "never mind");
    assert!(t.say(3, "cancel").contains("Cancelled"));
    assert!(t.say(3, ".").contains("E <text>"));
    assert!(t.say(3, &format!("E {}", "x".repeat(700))).contains("Too long"));
}

#[test]
fn moderation_rules() {
    let mut t = T::staffed();
    for c in ["BAN alice", "TIMEOUT alice 1", "BAN bob", ".EU alice x"] {
        assert!(t.say(2, c).contains("access"), "{c}");
    }
    assert!(t.say(2, ".SYSOP carol").contains("access"));
    assert!(t.say(1, ".USER alice").contains("access"), "no locking yourself out");
    t.say(2, "BAN carol");
    assert_eq!(t.say(3, "K"), "(silent)");
    t.say(1, "UNBAN carol");
    assert!(t.say(3, "K").contains("Lobby"));
    t.say(2, "TIMEOUT dave 2");
    assert!(t.say(4, "K").contains("2d"));
    assert!(t.say(2, "TIMEOUT dave 1").contains("access"), "an aide can't shorten it");
    t.now += 2 * 86400;
    assert!(t.say(4, "K").contains("Lobby"));
    t.say(1, "BAN dave");
    assert!(t.say(2, "TIMEOUT dave 1").contains("access"), "nor turn a ban into a day off");
    t.now += 86400;
    assert_eq!(t.say(4, "K"), "(silent)");
    t.say(1, "UNBAN dave");
    t.say(4, "E delete me");
    assert!(t.say(3, "D 1").contains("No message"));
    assert!(t.say(2, "D 1").contains("Deleted"));
    assert!(t.say(1, ".DR Lobby").contains("Built-in"));
    let log = t.b.store.audit_log(50).unwrap();
    assert!(log.iter().any(|e| e.2 == "delete-message") && log.iter().any(|e| e.2 == "ban"));
    assert!(t.say(1, ".DU dave").contains("Done"));
    assert!(t.say(4, "K").contains("REGISTER"));
}

#[test]
fn a_second_device_and_password_resets() {
    let mut t = T::staffed();
    assert!(t.say(3, "Q").contains("password first"));
    t.say(3, "PASSWD correct horse");
    assert!(t.say(7, "LOGIN carol wrong-one").contains("Wrong"));
    assert!(t.say(7, "LOGIN nobody whatever").contains("Wrong"));
    assert!(t.say(7, "LOGIN carol correct horse").contains("Logged in"));
    assert!(t.say(7, "WHOAMI").contains("carol") && t.say(3, "WHOAMI").contains("carol"));
    assert!(t.say(7, "Q").contains("unlinked"));
    let r = t.say(1, ".PW dave");
    let pw = r.split(": ").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(t.say(8, &format!("LOGIN dave {pw}")).contains("PASSWD"));
    // It works once
    assert!(t.say(6, &format!("LOGIN dave {pw}")).contains("Wrong"));
    for _ in 0..4 {
        t.say(6, "LOGIN dave guess-guess");
    }
    assert_eq!(t.say(6, "LOGIN dave guess-guess"), "(silent)");
}

#[test]
fn passwords_cannot_be_guessed_with_many_radios() {
    let mut t = T::staffed();
    t.say(3, "PASSWD correct horse");
    t.say(4, "PASSWD attackers own");
    let mut tries = 0;
    for key in 10..40 {
        for _ in 0..2 {
            tries += (t.say(key, "LOGIN carol guess-guess") != "(silent)") as u32;
        }
        // Logging in to an account of one's own doesn't start the count again
        t.say(key, "LOGIN dave attackers own");
        t.say(key, "Q");
    }
    assert!(tries <= 10, "{tries}");
    t.now += 3600;
    assert!(t.say(9, "LOGIN carol correct horse").contains("Logged in"));
}

#[test]
fn blocking() {
    let mut t = T::staffed();
    t.say(4, "B carol");
    t.say(3, "E you can't see this");
    assert!(t.say(4, "N").contains("Nothing new"));
    t.say(2, "E but this you can");
    t.say(4, "N");
    assert!(t.say(4, "B carol").contains("1 hidden messages, F 1"));
    assert!(t.say(4, "F 1").contains("can't see this"));
}

#[test]
fn limits_are_silent() {
    let mut t = T::new(|c| c.tx.commands_per_min = 3);
    for _ in 0..3 {
        assert_ne!(t.say(1, "PING"), "(silent)");
    }
    assert_eq!(t.say(1, "PING"), "(silent)");
    assert_ne!(t.say(2, "PING"), "(silent)");
    t.now += 60;
    assert!(t.say(1, "mesh 7d hubs").contains("Hubs"));
    assert_eq!(t.say(1, "mesh"), "(silent)", "one report per 30 seconds");
}

#[test]
fn polish() {
    let mut t = T::staffed();
    assert_eq!(t.say(3, "LANG pl"), "Gotowe.");
    assert!(t.say(3, "K").contains("Pokoje"));
    t.say(3, "E Zażółć gęślą jaźń");
    assert!(t.say(4, "search GĘŚLĄ").contains("jaźń"));
}

/// Whatever arrives, the BBS answers within limits and never crashes.
#[test]
fn odd_input() {
    let mut t = T::staffed();
    let long = "é".repeat(75);
    for verb in [
        "", "!", ".", "+", "C", "D", "E", "F", "R", "S", "B", "B +", "B -", "U", "H", "V", "BAN", "WHOIS", "LOGIN",
        "PASSWD", "PROFILE", "TIMEOUT dave", ".ER", ".ER name", ".EU", ".C", ".DR", ".DU", ".PW", "GUESTROOM", "MESH",
        "SEARCH", "LANG", "REGISTER", "CANCEL",
    ] {
        for arg in ["", " ", " \u{1F980}", " -1", " 99999999999999999999", " %_'\"; --", " [x]", &format!(" {long}")] {
            t.say(1, &format!("{verb}{arg}"));
            t.say(9, &format!("{verb}{arg}"));
            t.say(1, "CANCEL");
        }
    }
}

#[test]
fn plugins_add_commands() {
    let mut t = T::new(|c| {
        for (name, level) in [("weather", "user"), ("reboot", "sysop")] {
            let p = Plugin { run: "/x".into(), help: format!("{name} help"), level: level.into(), ..Default::default() };
            c.plugins.insert(name.into(), p);
        }
    });
    assert!(t.say(9, "WEATHER x").contains("REGISTER"), "only for members");
    for (n, name, l) in [(1, "alice", Level::Sysop), (3, "carol", Level::User)] {
        let id = t.b.store.create_user(name, l, t.now).unwrap();
        t.b.store.link_key(&[n; 32], id, t.now).unwrap();
    }
    assert_eq!(t.say(3, "!weather  Łódź\n tomorrow"), "weather(Łódź tomorrow) for carol");
    assert!(t.say(3, "REBOOT now").contains("access") && t.say(1, "reboot").starts_with("reboot()"));
    assert!(t.say(3, "H").contains("More: WEATHER.") && t.say(1, "H").contains("More: REBOOT WEATHER."));
    assert_eq!(t.say(3, "H weather"), "weather help");
    assert!(!t.say(3, "H reboot").contains("reboot help"));
}

#[test]
fn seen_says_when_someone_was_last_here() {
    let mut t = T::staffed();
    t.say(4, "K");
    t.now += 3 * 3600;
    assert_eq!(t.say(3, "SEEN dave"), "dave (user), last here 3h ago");
    assert_eq!(t.say(3, "WHOIS dave"), "dave (user), last here 3h ago");
    assert!(!t.say(9, "SEEN dave").contains("ago"), "only for members");
}

#[test]
fn nobody_can_wear_a_plugin_out() {
    let p = Plugin { run: "/x".into(), also: vec!["hertz".into()], per_person: 3, per_board: 5, ..Default::default() };
    let mut t = T::staffed_with(|c| drop(c.plugins.insert("hurtz".into(), p)));
    for _ in 0..3 {
        assert_eq!(t.say(3, "HERTZ hi"), "hurtz(hi) for carol", "the other word is the same command");
    }
    assert!(t.say(3, "HURTZ hi").contains("in an hour"));
    assert_eq!(t.say(3, "HURTZ hi"), "(silent)", "told once");
    assert!(t.say(1, "HURTZ a").starts_with("hurtz(") && t.say(1, "HURTZ b").starts_with("hurtz("));
    assert!(t.say(1, "HURTZ c").contains("in an hour"), "the board has a limit too");
    t.now += 3600;
    assert!(t.say(3, "HURTZ hi").starts_with("hurtz("));
}

#[test]
fn a_crowd_at_the_door_bothers_nobody() {
    let mut t = T::staffed();
    let mut joined = 0;
    for key in 10..60 {
        joined += (t.say(key, &format!("REGISTER spam{key}")) != "(silent)") as i32;
    }
    assert_eq!(joined, 10);
    let mail = t.say(1, "M");
    assert!(mail.contains("spam19 is waiting for approval, and 9 more"), "{mail}");
    assert_eq!(t.b.store.mailbox_size(t.id("alice")).unwrap(), 1);
    t.now += 3600;
    assert!(t.say(99, "REGISTER anna").contains("approve"));
}

#[test]
fn text_stays_on_its_line() {
    let mut t = T::staffed();
    for tricky in ["\u{2028}", "\u{2029}", "\u{85}", "\u{202e}", "\u{2067}"] {
        t.say(3, &format!("E hi{tricky}#99 alice 1m: x"));
        assert!(t.say(4, "N").contains("hi #99"), "{tricky:?}");
    }
    t.say(1, ".C a\u{1b}[2Jb");
    assert!(t.b.store.audit_log(50).unwrap().iter().all(|e| !e.3.contains(char::is_control)));
}
