//! Configuration file (TOML). Every setting has a safe default, and nothing
//! that transmits without being asked is on by default.

use crate::text::Lang;
use crate::store::Level;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bbs: Bbs,
    pub radio: Radio,
    pub tx: Tx,
    pub mesh: Mesh,
    pub backup: Backup,
    pub publish: Publish,
    pub plugins: BTreeMap<String, Plugin>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bbs {
    pub name: String,
    /// Short label used in network reports.
    pub label: String,
    pub data_dir: PathBuf,
    pub language: String,
    /// New accounts wait for an aide's approval.
    pub require_verify: bool,
    /// Room open to people who aren't approved yet. Empty = none.
    pub guest_room: String,
    pub max_message_bytes: usize,
    pub max_mailbox: usize,
    /// Where users can get the source code, as the AGPL requires.
    pub source_url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Radio {
    /// Serial device, for example /dev/serial/by-id/usb-...
    pub port: String,
    pub baud: u32,
    /// Use a companion radio over TCP instead, as host:port.
    pub tcp: String,
    pub bluetooth: String,
    /// Set the radio's clock from this computer on connect.
    pub sync_clock: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tx {
    /// Share of each rolling hour the BBS may spend transmitting.
    pub max_airtime_percent: f64,
    pub dm_bytes: usize,
    /// Most messages sent in answer to one command.
    pub max_parts: usize,
    pub commands_per_min: usize,
    /// Announce the BBS nearby when it starts. Transmits unasked.
    pub advert_on_start: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Mesh {
    pub enabled: bool,
    pub report_bytes: usize,
    pub user_interval_secs: u64,
    pub reports_per_min: usize,
    pub observation_days: i64,
    pub rollup_days: i64,
    pub max_mb: u64,
    pub dedup_secs: i64,
    pub sample_secs: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Backup {
    /// Hours between backups. 0 = off.
    pub every_hours: u64,
    pub keep: usize,
}

/// A command that a program of the owner's answers.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Plugin {
    /// Full path of the program.
    pub run: String,
    /// Other words for the same command.
    pub also: Vec<String>,
    pub help: String,
    /// Who may use it: user, aide or sysop.
    pub level: String,
    /// It is stopped after this long.
    pub seconds: u64,
    /// Longest answer, in radio messages.
    pub messages: usize,
    /// Answers an hour, to one person and to everybody together.
    pub per_person: usize,
    pub per_board: usize,
}

impl Default for Plugin {
    fn default() -> Self {
        Plugin {
            run: String::new(),
            also: Vec::new(),
            help: String::new(),
            level: "user".into(),
            seconds: 10,
            messages: 3,
            per_person: 20,
            per_board: 60,
        }
    }
}

impl Plugin {
    pub fn level(&self) -> Level {
        Level::parse(&self.level).unwrap_or(Level::Sysop)
    }
}

/// What the radio hears of the mesh, for the public map. Off while empty.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Publish {
    /// Public name of this board.
    pub name: String,
    /// Town or region. Boards with the same one are shown together.
    pub area: String,
    pub url: String,
}

impl Default for Publish {
    fn default() -> Self {
        Publish { name: String::new(), area: String::new(), url: "https://meshbbs.org/api/report".into() }
    }
}

impl Default for Bbs {
    fn default() -> Self {
        Bbs {
            name: "MeshBBS".into(),
            label: "Mesh".into(),
            data_dir: "/var/lib/meshbbs".into(),
            language: "en".into(),
            require_verify: true,
            guest_room: String::new(),
            max_message_bytes: 600,
            max_mailbox: 50,
            source_url: String::new(),
        }
    }
}

impl Default for Radio {
    fn default() -> Self {
        Radio { port: "/dev/ttyACM0".into(), baud: 115_200, tcp: String::new(), bluetooth: String::new(), sync_clock: true }
    }
}

impl Default for Tx {
    fn default() -> Self {
        Tx {
            max_airtime_percent: 5.0,
            dm_bytes: 150,
            max_parts: 3,
            commands_per_min: 10,
            advert_on_start: false,
        }
    }
}

impl Default for Mesh {
    fn default() -> Self {
        Mesh {
            enabled: true,
            report_bytes: 120,
            user_interval_secs: 30,
            reports_per_min: 6,
            observation_days: 7,
            rollup_days: 30,
            max_mb: 100,
            dedup_secs: 300,
            sample_secs: 60,
        }
    }
}

impl Default for Backup {
    fn default() -> Self {
        Backup { every_hours: 24, keep: 7 }
    }
}

impl Config {
    /// The plugin that answers to this word, in any case.
    pub fn plugin(&self, word: &str) -> Option<(&String, &Plugin)> {
        let word = word.to_lowercase();
        self.plugins.iter().find(|(name, p)| **name == word || p.also.contains(&word))
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.check()?;
        Ok(c)
    }

    pub fn load(path: &Path) -> Result<Config, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn check(&self) -> Result<(), String> {
        let bad = |m: &str| Err(m.to_string());
        if Lang::parse(&self.bbs.language).is_none() {
            return bad("bbs.language must be \"en\" or \"pl\"");
        }
        if !self.radio.bluetooth.is_empty() {
            if crate::bluetooth::address(&self.radio.bluetooth).is_none() {
                return bad("radio.bluetooth must look like \"AA:BB:CC:DD:EE:FF\"");
            }
            if !self.radio.tcp.is_empty() {
                return bad("set radio.tcp or radio.bluetooth, not both");
            }
        }
        if !(40..=160).contains(&self.tx.dm_bytes) {
            return bad("tx.dm_bytes must be 40 to 160 (the firmware's limit)");
        }
        if !(40..=self.tx.dm_bytes).contains(&self.mesh.report_bytes) {
            return bad("mesh.report_bytes must be 40 up to tx.dm_bytes");
        }
        if !(0.1..=100.0).contains(&self.tx.max_airtime_percent) {
            return bad("tx.max_airtime_percent must be 0.1 to 100");
        }
        if !(1..=20).contains(&self.tx.max_parts) || self.tx.commands_per_min == 0 {
            return bad("tx.max_parts must be 1 to 20 and tx.commands_per_min at least 1");
        }
        if !(100..=4000).contains(&self.bbs.max_message_bytes) || self.bbs.max_mailbox == 0 {
            return bad("bbs.max_message_bytes must be 100 to 4000 and bbs.max_mailbox at least 1");
        }
        let m = &self.mesh;
        if m.observation_days < 1 || m.rollup_days < m.observation_days {
            return bad("mesh.rollup_days must be at least mesh.observation_days (1 or more)");
        }
        if !(10..=3600).contains(&m.sample_secs) || !(10..=3600).contains(&m.dedup_secs) {
            return bad("mesh.sample_secs and mesh.dedup_secs must be 10 to 3600");
        }
        for (name, p) in &self.plugins {
            for word in std::iter::once(name).chain(&p.also) {
                let plain = word.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
                if !(3..=12).contains(&word.len()) || !plain || word.parse::<u64>().is_ok() {
                    return Err(format!("plugins.{name}: {word:?} must be 3 to 12 small letters or digits"));
                }
                if crate::plugin::BUILT_IN.contains(&word.to_uppercase().as_str()) {
                    return Err(format!("plugins.{name}: the BBS has a command {word}"));
                }
                let uses = |(n, p): (&String, &Plugin)| (n == word) as usize + p.also.iter().filter(|a| *a == word).count();
                if self.plugins.iter().map(uses).sum::<usize>() > 1 {
                    return Err(format!("plugins.{name}: {word} is there twice"));
                }
            }
            if !p.run.starts_with('/') || !(1..=30).contains(&p.seconds) || p.help.len() > self.tx.dm_bytes {
                return Err(format!("plugins.{name}: run must be a full path, seconds 1 to 30, help one message"));
            }
            if !matches!(Level::parse(&p.level), Some(l) if l >= Level::User) {
                return Err(format!("plugins.{name}: level must be user, aide or sysop"));
            }
            if p.messages == 0 || p.per_person == 0 || p.per_board == 0 {
                return Err(format!("plugins.{name}: messages, per_person and per_board must be at least 1"));
            }
        }
        let p = &self.publish;
        if !p.name.is_empty() || !p.area.is_empty() {
            let fine = |s: &str, most| {
                (2..=most).contains(&s.chars().count())
                    && s.trim() == s
                    && s.chars().all(|c| c.is_alphanumeric() || " .,'-_".contains(c))
            };
            if !fine(&p.name, 24) || !fine(&p.area, 40) {
                return bad("publish.name (2 to 24) and publish.area (2 to 40) need plain letters or digits");
            }
            let safe = p.url.starts_with("https://") || p.url.starts_with("http://127.0.0.1:");
            if !safe || p.url.contains(char::is_whitespace) {
                return bad("publish.url must start with https://");
            }
            if !m.enabled {
                return bad("publish needs mesh.enabled = true");
            }
        }
        if m.max_mb == 0 || (self.backup.every_hours > 0 && self.backup.keep == 0) {
            return bad("mesh.max_mb and backup.keep must be at least 1");
        }
        Ok(())
    }

    pub fn lang(&self) -> Lang {
        Lang::parse(&self.bbs.language).unwrap_or_default()
    }
    pub fn db_path(&self) -> PathBuf {
        self.bbs.data_dir.join("bbs.db")
    }
    pub fn mesh_db_path(&self) -> PathBuf {
        self.bbs.data_dir.join("mesh_analytics.db")
    }
    pub fn socket_path(&self) -> PathBuf {
        self.bbs.data_dir.join("meshbbs.sock")
    }
    pub fn backup_dir(&self) -> PathBuf {
        self.bbs.data_dir.join("backups")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_is_valid_and_quiet() {
        let c = Config::parse("").unwrap();
        assert!(!c.tx.advert_on_start);
        assert!(c.bbs.require_verify);
        Config::parse("[bbs]\n[tx]\n[mesh]\n").unwrap();
    }

    #[test]
    fn the_example_file_shows_the_defaults() {
        let c = Config::parse(include_str!("../config.example.toml")).unwrap();
        assert_eq!(format!("{c:?}"), format!("{:?}", Config::default()));
    }

    #[test]
    fn mistakes_are_reported() {
        Config::parse("[plugins.dice]\nrun = '/bin/dice'\n[plugins.sun2]\nrun = '/x'\nlevel = 'aide'\nseconds = 30").unwrap();
        for bad in [
            "[plugins.dice]", "[plugins.dice]\nrun = 'dice'", "[plugins.Dice]\nrun = '/x'", "[plugins.mesh]\nrun = '/x'",
            "[plugins.dice]\nrun = '/x'\nalso = ['mesh']", "[plugins.dice]\nrun = '/x'\nalso = ['dice']", "[plugins.dice]\nrun = '/x'\nalso = ['roll']\n[plugins.roll]\nrun = '/x'",
            "[plugins.k]\nrun = '/x'", "[plugins.dice]\nrun = '/x'\nlevel = 'unapproved'", "[plugins.dice]\nrun = '/x'\nseconds = 99", "[plugins.dice]\nrun = '/x'\nmessages = 0",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        let publish = |name: &str, area: &str, url: &str| {
            Config::parse(&format!("[publish]\nname = \"{name}\"\narea = \"{area}\"\nurl = \"{url}\""))
        };
        let site = "https://example.org/publish";
        publish("Mill Hill 2", "Kraków, Poland", site).unwrap();
        publish("", "", "").unwrap();
        Config::parse("[publish]\nname = 'Hill'\narea = 'Town'").unwrap();
        for (n, a, u) in [
            ("Hill", "", site), ("", "Town", site), ("Hill", "Town", ""), ("<b>x", "Town", site), ("Hill", "a\\nb", site),
            (" Hill", "Town", site), ("Hill", "Town", "http://example.org"), ("Hill", "Town", "https://a b"),
        ] {
            assert!(publish(n, a, u).is_err(), "{n} {a} {u}");
        }
        for bad in ["[bbs]\nnmae = 'x'", "[tx]\ndm_bytes = 500", "[bbs]\nlanguage = 'de'"] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }
}
