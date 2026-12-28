//! Fitting text into radio messages, and the English and Polish wording.

/// Pack lines into messages of at most `max` UTF-8 bytes. Long lines continue
/// in the next message; nothing is ever cut off.
pub fn pack(lines: &[String], max: usize) -> Vec<String> {
    let max = max.max(8);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for line in lines {
        for piece in split(line, max) {
            if !cur.is_empty() && cur.len() + 1 + piece.len() > max {
                out.push(std::mem::take(&mut cur));
            }
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(piece);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Split one line at spaces where possible, always on a character boundary.
pub fn split(line: &str, max: usize) -> Vec<&str> {
    let mut rest = line;
    let mut out = Vec::new();
    while rest.len() > max {
        let mut end = max;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if let Some(sp) = rest[..end].rfind(' ') {
            if sp > end * 2 / 3 {
                end = sp;
            }
        }
        out.push(&rest[..end]);
        rest = rest[end..].trim_start_matches(' ');
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest);
    }
    out
}

/// Characters that take no space or turn text around, good only for disguises.
pub fn invisible(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}')
}

/// Unicode's own line breaks, and marks that turn the direction of text.
fn tricky(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Make user text safe to show inside a list of messages: one line, no control
/// characters. Otherwise a line break could fake a message from someone else.
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = if c.is_control() || tricky(c) { ' ' } else { c };
        if c == ' ' && out.ends_with(' ') {
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Compact age: `5m`, `2h`, `3d`.
pub fn ago(secs: i64) -> String {
    match secs.max(0) {
        s if s < 3600 => format!("{}m", (s / 60).max(1)),
        s if s < 86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Pl,
}

impl Lang {
    pub fn parse(s: &str) -> Option<Lang> {
        match s.to_ascii_lowercase().as_str() {
            "en" => Some(Lang::En),
            "pl" => Some(Lang::Pl),
            _ => None,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Pl => "pl",
        }
    }
}

/// One phrase in both languages. `{}` marks are filled in order.
#[derive(Clone, Copy)]
pub struct T(pub &'static str, pub &'static str);

impl T {
    pub fn get(self, lang: Lang) -> &'static str {
        match lang {
            Lang::En => self.0,
            Lang::Pl => self.1,
        }
    }

    pub fn fill(self, lang: Lang, args: &[&dyn std::fmt::Display]) -> String {
        let mut parts = self.get(lang).split("{}");
        let mut out = parts.next().unwrap_or("").to_string();
        let mut args = args.iter();
        for p in parts {
            if let Some(a) = args.next() {
                out.push_str(&a.to_string());
            }
            out.push_str(p);
        }
        out
    }
}

macro_rules! phrases {
    ($($name:ident: $en:expr, $pl:expr;)*) => {
        $(pub const $name: T = T($en, $pl);)*
        #[cfg(test)]
        pub const ALL: &[(&str, T)] = &[$((stringify!($name), $name)),*];
    };
}

phrases! {
    // Accounts
    WELCOME: "{}\nNew here? REGISTER <name>\nH = help", "{}\nNowy? REGISTER <nazwa>\nH = pomoc";
    REG_USAGE: "REGISTER <name>: 3-20 letters, digits, - or _", "REGISTER <nazwa>: 3-20 liter, cyfr, - lub _";
    REG_TAKEN: "'{}' is taken. Pick another name.", "'{}' jest zajete. Wybierz inna nazwe.";
    REG_ALREADY: "You are already registered as {}.", "Masz juz konto: {}.";
    REG_OK: "Welcome, {}! This device is your key, no password needed. H = help", "Witaj, {}! To urzadzenie jest twoim kluczem, bez hasla. H = pomoc";
    REG_SYSOP: "Welcome, {}! You are the sysop. H = help", "Witaj, {}! Jestes sysopem. H = pomoc";
    ANNOUNCED: "Announced to the network.", "Ogloszono w sieci.";
    REG_PENDING: "Welcome, {}! An aide must approve you before you can read and post.", "Witaj, {}! Konto czeka na zatwierdzenie przez opiekuna.";
    NOT_REGISTERED: "Register first: REGISTER <name>", "Najpierw zaloz konto: REGISTER <nazwa>";
    PENDING_ACCT: "Your account is waiting for approval.", "Twoje konto czeka na zatwierdzenie.";
    SUSPENDED: "Your account is suspended for {} more.", "Konto zawieszone jeszcze na {}.";
    LOGIN_USAGE: "LOGIN <name> <password> links this device to your account.", "LOGIN <nazwa> <haslo> laczy to urzadzenie z kontem.";
    LOGIN_BAD: "Wrong name or password.", "Zla nazwa lub haslo.";
    LOGIN_OK: "Logged in as {}. This device now remembers you.", "Zalogowano jako {}. To urzadzenie cie pamieta.";
    MUST_CHANGE: "Temporary password used. Set a new one: PASSWD <new>", "Uzyto hasla tymczasowego. Ustaw nowe: PASSWD <nowe>";
    LOGOUT_OK: "This device is unlinked. LOGIN to return.", "Urzadzenie odlaczone. LOGIN aby wrocic.";
    LOGOUT_NOPW: "Set a password first (PASSWD <new>) or you can't get back in. Q! to leave anyway.", "Najpierw ustaw haslo (PASSWD <nowe>), inaczej nie wrocisz. Q! aby wyjsc mimo to.";
    PASSWD_USAGE: "PASSWD <new>: 8+ characters. It is only for linking another device.", "PASSWD <nowe>: min. 8 znakow. Tylko do laczenia innego urzadzenia.";
    PASSWD_OK: "Password set.", "Haslo ustawione.";
    WHOAMI: "{} ({}), room: {}", "{} ({}), pokoj: {}";
    PROFILE_USAGE: "PROFILE <display name>, or PROFILE - to clear", "PROFILE <wyswietlana nazwa>, PROFILE - usuwa";
    LANG_USAGE: "LANG en | LANG pl", "LANG en | LANG pl";
    DONE: "Done.", "Gotowe.";
    // Rooms
    NO_ROOM: "No room '{}'. K lists rooms.", "Brak pokoju '{}'. K = lista pokoi.";
    ROOM_NOW: "Room: {}{}. {} new.", "Pokoj: {}{}. Nowe: {}.";
    ROOMS: "Rooms (C <number>):", "Pokoje (C <numer>):";
    NOTHING_NEW: "Nothing new in {}.", "Nic nowego: {}.";
    NOTHING_ANYWHERE: "Nothing new in any room.", "Nic nowego w zadnym pokoju.";
    EMPTY: "No messages here.", "Brak wiadomosci.";
    MORE_NEW: "+{} more: N", "+{} dalej: N";
    MORE_F: "more: F", "dalej: F";
    MORE_R: "older: R", "starsze: R";
    MORE: "+ for more", "+ = dalej";
    NO_MORE: "Nothing more to show.", "To juz wszystko.";
    SKIPPED: "Skipped {}.", "Pominieto: {}.";
    READ_ONLY: "This room is read-only.", "Ten pokoj jest tylko do odczytu.";
    // Writing
    POST_USAGE: "E <text> posts here. E alone starts a longer message.", "E <tekst> publikuje. Samo E = dluzsza wiadomosc.";
    POSTED: "Posted #{} in {}.", "Dodano #{} w {}.";
    DRAFT: "Send your text in parts. '.' posts it, CANCEL drops it.", "Wysylaj tekst w czesciach. '.' publikuje, CANCEL usuwa.";
    DRAFT_PART: "{}/{} bytes. '.' to post.", "{}/{} bajtow. '.' publikuje.";
    TOO_LONG: "Too long: {} of {} bytes.", "Za dlugie: {} z {} bajtow.";
    CANCELLED: "Cancelled.", "Anulowano.";
    MAIL_USAGE: "In Mail: E <name> <text>", "W Mail: E <nazwa> <tekst>";
    MAIL_SENT: "Mail to {} saved.", "Poczta do {} zapisana.";
    MAIL_FULL: "{}'s mailbox is full.", "Skrzynka {} jest pelna.";
    MAIL_WAIT: "[{} mail: M]", "[poczta: {}: M]";
    NO_USER: "No user '{}'.", "Brak uzytkownika '{}'.";
    DELETED: "Deleted #{}.", "Usunieto #{}.";
    NO_MESSAGE: "No message #{} you can use here.", "Brak dostepnej wiadomosci #{}.";
    SEARCH_USAGE: "SEARCH <text>, 2+ characters", "SEARCH <tekst>, min. 2 znaki";
    NO_MATCH: "No matches.", "Brak wynikow.";
    // People
    BLOCKED: "{} is blocked.", "{}: zablokowano.";
    UNBLOCKED: "{} is no longer blocked.", "{}: odblokowano.";
    UNBLOCKED_N: "{} is no longer blocked. {} hidden messages, F {} to read.", "{}: odblokowano. Ukryte: {}, czytaj: F {}.";
    ONLINE: "Active in the last hour:", "Aktywni w ostatniej godzinie:";
    NOBODY: "Nobody.", "Nikt.";
    STATS: "{} users, {} rooms, {} messages", "Konta: {}, pokoje: {}, wiadomosci: {}";
    PING_HOPS: "pong: SNR {} dB, {} hops", "pong: SNR {} dB, hopy: {}";
    PING_DIRECT: "pong: SNR {} dB, direct route", "pong: SNR {} dB, trasa bezposrednia";
    ABOUT: "MeshBBS {}, AGPL-3.0. Source: {}", "MeshBBS {}, AGPL-3.0. Kod: {}";
    // Moderation
    DENIED: "You don't have access to that.", "Brak uprawnien.";
    NOBODY_PENDING: "Nobody is waiting.", "Nikt nie czeka.";
    PENDING_LIST: "Waiting (V <name>):", "Oczekuja (V <nazwa>):";
    NOW_LEVEL: "{} is now {}.", "{}: teraz {}.";
    BANNED: "{} is banned.", "{}: zbanowano.";
    TIMEOUT_USAGE: "TIMEOUT <name> <1-5 days>", "TIMEOUT <nazwa> <1-5 dni>";
    UNBANNED: "{} can use the BBS again.", "{}: odbanowano.";
    TEMP_PW: "Temporary password for {}: {}", "Haslo tymczasowe {}: {}";
    ROOM_MADE: "Room {} is number {}.", "Pokoj {} ma numer {}.";
    ROOM_EXISTS: "That room name is taken.", "Taka nazwa juz istnieje.";
    ROOM_BUILTIN: "Built-in rooms can't be deleted.", "Nie mozna usunac wbudowanego pokoju.";
    ER_USAGE: ".ER name|desc|level|ro|order <value>", ".ER name|desc|level|ro|order <wartosc>";
    ACCESS_OPEN: "New accounts no longer need approval.", "Nowe konta nie wymagaja zatwierdzenia.";
    ACCESS_CLOSED: "New accounts need approval.", "Nowe konta wymagaja zatwierdzenia.";
    // Errors
    PLUGIN_BAD: "{} didn't work. Try again later.", "{} nie dziala. Sprobuj pozniej.";
    PLUGIN_BUSY: "Busy. Try again in a minute.", "Zajete. Sprobuj za minute.";
    PLUGIN_ENOUGH: "Enough of that for now. Try again in an hour.", "Na razie wystarczy. Sprobuj za godzine.";
    SEEN: "last here {} ago", "ostatnio {} temu";
    PLUGINS: "More: {}. H <word> explains", "Wiecej: {}. H <slowo> wyjasnia";
    UNKNOWN: "Unknown command. H = help", "Nieznane polecenie. H = pomoc";
    OOPS: "Something went wrong. Try again later.", "Cos poszlo nie tak. Sprobuj pozniej.";
    // Mesh reports
    MESH_OFF: "Network statistics are off.", "Statystyki sieci sa wylaczone.";
    MESH_HELP: "mesh [1h|24h|7d] routes hubs hops last links alt repeaters health", "mesh [1h|24h|7d] routes hubs hops last links alt repeaters health";
    MESH_NODATA: "{}: no data yet. Coverage {}", "{}: brak danych. Pokrycie {}";
    MESH_SUM1: "{} {}: RX {} / unique {}", "{} {}: RX {} / unikalne {}";
    MESH_SUM2: "Repeaters {} | avg hops {}", "Przekazniki {} | sr. hopy {}";
    MESH_SUM3: "Noise {} | RX air {}", "Szum {} | RX {}";
    MESH_COVER: "Coverage {}", "Pokrycie {}";
    MESH_ROUTES: "Routes {} (n={})", "Trasy {} (n={})";
    MESH_HUBS: "Hubs {} (n={})", "Huby {} (n={})";
    MESH_LASTHOP: "Last hop {} (n={})", "Ostatni hop {} (n={})";
    MESH_HOPS: "Hops {} (n={})", "Hopy {} (n={})";
    MESH_LINKS: "Links {} (n={})", "Pary {} (n={})";
    MESH_ALT: "Alt paths {}: {} distinct", "Inne trasy {}: {} roznych";
    MESH_REPS: "Repeaters heard:", "Slyszane przekazniki:";
    MESH_OTHER: "Other", "Inne";
    MESH_ZERO: "direct", "bezp.";
    MESH_HEALTH: "Cover 24h {}\nLast packet {}\nDropped {} | bad {}\nDB {}", "Pokrycie 24h {}\nOst. pakiet {}\nPominiete {} | zle {}\nBaza {}";
    MESH_NEVER: "never", "nigdy";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packing_keeps_every_character() {
        let long = "zażółć gęślą jaźń ".repeat(30);
        let lines = vec!["a".to_string(), long.clone(), "🦀".repeat(60), "end".into()];
        let out = pack(&lines, 50);
        assert!(out.iter().all(|m| m.len() <= 50));
        let strip = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        assert_eq!(strip(&out.concat()), strip(&lines.concat()));
    }

    #[test]
    fn line_breaks_cannot_fake_a_message() {
        assert_eq!(one_line("hi\nSysop: moved\x1b[2J"), "hi Sysop: moved [2J");
    }

    #[test]
    fn both_languages_have_the_same_blanks() {
        for (name, t) in ALL {
            assert_eq!(t.0.matches("{}").count(), t.1.matches("{}").count(), "{name}");
            assert!(t.0.len() <= 150 && t.1.len() <= 150, "{name} is too long for one message");
        }
        assert_eq!(ROOM_MADE.fill(Lang::Pl, &[&"Net", &7]), "Pokoj Net ma numer 7.");
    }
}
