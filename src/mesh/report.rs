//! `!mesh` reports. Each fits in one message.

use super::store::{MeshStore, Node, DROPPED, MALFORMED};
use crate::store::Result;
use crate::text::{self, ago, Lang};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Summary,
    Routes,
    Hubs,
    Hops,
    LastHop,
    Links,
    Alternates,
    Repeaters,
    Health,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Query {
    pub kind: Kind,
    pub hours: i64,
}

impl Query {
    /// Reads `[1h|24h|7d] [report]` in either order. `None` shows the help.
    pub fn parse(s: &str) -> Option<Query> {
        let mut q = Query { kind: Kind::Summary, hours: 24 };
        for w in s.split_whitespace() {
            match w.to_lowercase().as_str() {
                "1h" => q.hours = 1,
                "24h" => q.hours = 24,
                "7d" => q.hours = 168,
                "routes" => q.kind = Kind::Routes,
                "hubs" => q.kind = Kind::Hubs,
                "hops" => q.kind = Kind::Hops,
                "last" => q.kind = Kind::LastHop,
                "links" => q.kind = Kind::Links,
                "alt" => q.kind = Kind::Alternates,
                "repeaters" => q.kind = Kind::Repeaters,
                "health" => q.kind = Kind::Health,
                _ => return None,
            }
        }
        Some(q)
    }

    fn window(self) -> &'static str {
        match self.hours {
            1 => "1h",
            24 => "24h",
            _ => "7d",
        }
    }
}

fn id(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// `A3>B7>2F`, or an empty string for a packet heard directly.
pub fn route(width: u8, path: &[u8]) -> String {
    path.chunks(width.max(1) as usize).map(id).collect::<Vec<_>>().join(">")
}

/// Repeaters on a path, each listed once.
pub fn distinct_ids(width: u8, path: &[u8]) -> Vec<String> {
    let mut v: Vec<String> = path.chunks(width.max(1) as usize).map(id).collect();
    v.sort();
    v.dedup();
    v
}

/// Everything the reports and exports need about one period.
#[derive(Default)]
pub struct Totals {
    pub copies: i64,
    pub unique: i64,
    pub routes: HashMap<String, i64>,
    pub hubs: HashMap<String, i64>,
    pub last: HashMap<String, i64>,
    pub links: HashMap<String, i64>,
    /// Packets by number of hops.
    pub hops: Vec<i64>,
}

impl Totals {
    pub fn load(s: &MeshStore, since: i64) -> Result<Totals> {
        let mut t = Totals { hops: vec![0; 64], ..Default::default() };
        s.observations(since, |o| {
            t.unique += 1;
            t.copies += o.copies;
            t.hops[(o.hops & 63) as usize] += 1;
            let ids: Vec<String> = o.path.chunks(o.width.max(1) as usize).map(id).collect();
            *t.routes.entry(ids.join(">")).or_default() += 1;
            if let Some(l) = ids.last() {
                *t.last.entry(l.clone()).or_default() += 1;
            }
            let mut pairs: Vec<String> = ids.windows(2).map(|p| format!("{}>{}", p[0], p[1])).collect();
            pairs.sort();
            pairs.dedup();
            for p in pairs {
                *t.links.entry(p).or_default() += 1;
            }
            for h in distinct_ids(o.width, &o.path) {
                *t.hubs.entry(h).or_default() += 1;
            }
        })?;
        Ok(t)
    }

    fn at(&self, rank: i64) -> usize {
        let mut seen = 0;
        self.hops.iter().position(|n| {
            seen += n;
            seen > rank
        }).unwrap_or(0)
    }

    pub fn median(&self) -> f64 {
        (self.at((self.unique - 1) / 2) + self.at(self.unique / 2)) as f64 / 2.0
    }

    pub fn p90(&self) -> usize {
        self.at((self.unique * 9 + 9) / 10 - 1)
    }

    pub fn mean(&self) -> f64 {
        let sum: i64 = self.hops.iter().enumerate().map(|(h, n)| h as i64 * n).sum();
        sum as f64 / self.unique.max(1) as f64
    }
}

/// Largest first; ties in name order so results are stable.
pub fn ranked(m: &HashMap<String, i64>) -> Vec<(&str, i64)> {
    let mut v: Vec<_> = m.iter().map(|(k, n)| (k.as_str(), *n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    v
}

fn percent(n: i64, of: i64) -> i64 {
    (n * 200 + of) / (of * 2).max(1)
}

fn span(secs: i64) -> String {
    format!("{}h{:02}m", secs / 3600, secs / 60 % 60)
}

/// The name behind a path ID, only if exactly one known repeater matches.
pub fn resolve<'a>(nodes: &'a [Node], id: &str) -> Option<&'a Node> {
    let want = crate::proto::companion::unhex(id)?;
    let mut hits = nodes.iter().filter(|n| n.key.starts_with(&want));
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// Shorten a long route in the middle.
fn brief(route: &str, max: usize) -> String {
    if route.len() <= max {
        return route.to_string();
    }
    let ids: Vec<&str> = route.split('>').collect();
    format!("{}>..{}..>{}", ids[0], ids.len() - 2, ids[ids.len() - 1])
}

/// Add whole lines while they fit; drop the rest.
fn fit(lines: Vec<String>, max: usize) -> String {
    let mut out = String::new();
    for l in lines {
        let l = &l[..text::split(&l, max)[0].len()];
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + l.len() > max {
            break;
        }
        if sep == 1 {
            out.push('\n');
        }
        out.push_str(l);
    }
    out
}

pub struct Context<'a> {
    pub store: &'a MeshStore,
    pub label: &'a str,
    pub now: i64,
    pub sample_secs: i64,
    pub max: usize,
}

pub fn write(c: &Context, q: Query, lang: Lang) -> Result<String> {
    let since = c.now - q.hours * 3600;
    let step = c.sample_secs * 5 / 2;
    let win = q.window();
    match q.kind {
        Kind::Repeaters => return repeaters(c, lang),
        Kind::Health => return health(c, step, lang),
        _ => {}
    }
    let cover = c.store.coverage(since, step)?;
    let t = Totals::load(c.store, since)?;
    if t.unique == 0 {
        return Ok(fit(vec![text::MESH_NODATA.fill(lang, &[&win, &span(cover.secs)])], c.max));
    }
    let n = t.unique;
    let share = |(k, v): &(&str, i64)| format!("{k} {}%", percent(*v, n));
    let two_per_line = |v: Vec<(&str, i64)>| -> Vec<String> {
        v[..v.len().min(8)].chunks(2).map(|p| p.iter().map(share).collect::<Vec<_>>().join(" | ")).collect()
    };
    let mut lines = Vec::new();
    match q.kind {
        Kind::Summary => {
            lines.push(text::MESH_SUM1.fill(lang, &[&c.label, &win, &t.copies, &n]));
            lines.push(text::MESH_SUM2.fill(lang, &[&t.hubs.len(), &format!("{:.1}", t.mean())]));
            let noise = cover.noise.map_or("?".into(), |x| format!("{x}dBm"));
            let air = match cover.secs {
                0 => "?".into(),
                s => format!("{:.1}%", cover.rx_air as f64 * 100.0 / s as f64),
            };
            lines.push(text::MESH_SUM3.fill(lang, &[&noise, &air]));
            lines.push(text::MESH_COVER.fill(lang, &[&span(cover.secs)]));
        }
        Kind::Routes => {
            lines.push(text::MESH_ROUTES.fill(lang, &[&win, &n]));
            let top = ranked(&t.routes);
            let shown = top.len().min(3);
            for (r, v) in &top[..shown] {
                let r = if r.is_empty() { text::MESH_ZERO.get(lang).into() } else { brief(r, 24) };
                lines.push(format!("{r} {}%", percent(*v, n)));
            }
            let rest = n - top[..shown].iter().map(|x| x.1).sum::<i64>();
            if rest > 0 {
                lines.push(format!("{} {}%", text::MESH_OTHER.get(lang), percent(rest, n)));
            }
        }
        Kind::Hubs => {
            lines.push(text::MESH_HUBS.fill(lang, &[&win, &n]));
            lines.extend(two_per_line(ranked(&t.hubs)));
        }
        Kind::LastHop => {
            lines.push(text::MESH_LASTHOP.fill(lang, &[&win, &n]));
            lines.extend(two_per_line(ranked(&t.last)));
        }
        Kind::Links => {
            lines.push(text::MESH_LINKS.fill(lang, &[&win, &n]));
            lines.extend(two_per_line(ranked(&t.links)));
        }
        Kind::Hops => {
            let h = &t.hops;
            let far: i64 = h[4..].iter().sum();
            let p90 = if t.p90() >= 4 { "4+".into() } else { t.p90().to_string() };
            lines.push(text::MESH_HOPS.fill(lang, &[&win, &n]));
            lines.push(format!("0:{} 1:{} 2:{}", h[0], h[1], h[2]));
            lines.push(format!("3:{} 4+:{far}", h[3]));
            lines.push(format!("Median {} | P90 {p90}", t.median()));
        }
        Kind::Alternates => {
            let alts = c.store.alternates(since)?;
            lines.push(text::MESH_ALT.fill(lang, &[&win, &alts.len()]));
            for ((w, path), count) in alts.iter().take(4) {
                let r = route(*w, path);
                let r = if r.is_empty() { text::MESH_ZERO.get(lang).into() } else { brief(&r, 24) };
                lines.push(format!("{r} x{count}"));
            }
        }
        Kind::Repeaters | Kind::Health => unreachable!("handled above"),
    }
    Ok(fit(lines, c.max))
}

fn repeaters(c: &Context, lang: Lang) -> Result<String> {
    let nodes = c.store.nodes()?;
    let mut lines = vec![text::MESH_REPS.get(lang).to_string()];
    for n in &nodes {
        // One byte is enough unless another repeater shares it
        let short = resolve(&nodes, &id(&n.key[..1])).is_some();
        let hash = id(&n.key[..if short { 1 } else { 2 }]);
        let label: String = n.label.chars().take(16).collect();
        lines.push(format!("{hash} {label} {}", ago(c.now - n.last_seen)));
    }
    if nodes.is_empty() {
        lines.push(text::NOBODY.get(lang).into());
    }
    Ok(fit(lines, c.max))
}

fn health(c: &Context, step: i64, lang: Lang) -> Result<String> {
    let since = c.now - 86400;
    let cover = span(c.store.coverage(since, step)?.secs);
    let last = match c.store.last_obs()? {
        Some(t) => ago(c.now - t),
        None => text::MESH_NEVER.get(lang).into(),
    };
    let traffic = c.store.traffic(since)?;
    let count = |k| traffic.iter().filter(|t| t.0 == k).map(|t| t.2).sum::<i64>();
    let size = format!("{:.1}MB", c.store.size()? as f64 / 1e6);
    let all = text::MESH_HEALTH
        .fill(lang, &[&cover, &last, &count(DROPPED), &count(MALFORMED), &size]);
    Ok(fit(all.lines().map(String::from).collect(), c.max))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(routes: &[(&[u8], i64)]) -> MeshStore {
        let mut s = MeshStore::open_memory().unwrap();
        let mut id = 1;
        for (path, n) in routes {
            for _ in 0..*n {
                s.add_obs(id, 1000, 5, path.len() as u8, &(1, path.to_vec()), -90, 20, 40).unwrap();
                id += 1;
            }
        }
        s
    }

    fn run(s: &MeshStore, q: &str, lang: Lang) -> String {
        let c = Context { store: s, label: "BZG", now: 2000, sample_secs: 60, max: 120 };
        write(&c, Query::parse(q).unwrap(), lang).unwrap()
    }

    /// 500 packets shaped like the example in the specification.
    fn example() -> MeshStore {
        store(&[
            (&[0xA3, 0xB7, 0x2F], 210),
            (&[0xA3, 0x2F], 115),
            (&[0xC8, 0x2F], 75),
            (&[], 20),
            (&[0x11], 80),
        ])
    }

    #[test]
    fn routes_and_hubs_have_correct_shares() {
        let s = example();
        assert_eq!(
            run(&s, "routes", Lang::En),
            "Routes 24h (n=500)\nA3>B7>2F 42%\nA3>2F 23%\n11 16%\nOther 19%"
        );
        assert_eq!(
            run(&s, "24h hubs", Lang::En),
            "Hubs 24h (n=500)\n2F 80% | A3 65%\nB7 42% | 11 16%\nC8 15%"
        );
        assert_eq!(
            run(&s, "last", Lang::Pl),
            "Ostatni hop 24h (n=500)\n2F 80% | 11 16%"
        );
        assert_eq!(
            run(&s, "links", Lang::En),
            "Links 24h (n=500)\nA3>B7 42% | B7>2F 42%\nA3>2F 23% | C8>2F 15%"
        );
    }

    #[test]
    fn hop_distribution_matches_the_specification() {
        let s = store(&[(&[], 20), (&[1], 80), (&[1; 2], 150), (&[1; 3], 170), (&[1; 6], 80)]);
        assert_eq!(
            run(&s, "hops", Lang::En),
            "Hops 24h (n=500)\n0:20 1:80 2:150\n3:170 4+:80\nMedian 2.5 | P90 4+"
        );
    }

    #[test]
    fn a_repeater_counts_once_per_packet() {
        let s = store(&[(&[0x2F, 0xA3, 0x2F], 10)]);
        assert!(run(&s, "hubs", Lang::En).contains("2F 100%"));
    }

    #[test]
    fn no_data_says_so() {
        let s = store(&[]);
        assert_eq!(run(&s, "", Lang::En), "24h: no data yet. Coverage 0h00m");
        assert!(run(&s, "health", Lang::En).contains("never"));
    }

    #[test]
    fn every_report_fits_in_both_languages() {
        let mut s = store(&[(&[7; 60], 5), (&[1, 2, 3, 4, 5, 6, 7, 8, 9], 3)]);
        s.add_copy(1, Some(&(2, vec![9; 60]))).unwrap();
        for i in 0..40u8 {
            s.heard(&[i / 2; 32], 2, "Przekaźnik Żółć 🦀🦀🦀🦀", 1500).unwrap();
        }
        for k in ["", "routes", "hubs", "hops", "last", "links", "alt", "repeaters", "health"] {
            for lang in [Lang::En, Lang::Pl] {
                let r = run(&s, k, lang);
                assert!(!r.is_empty() && r.len() <= 120, "{k}: {} bytes", r.len());
            }
        }
    }

    #[test]
    fn shared_prefixes_are_not_guessed() {
        let mut s = store(&[]);
        for k in [[0xA3, 1], [0xA3, 2], [0x2F, 9]] {
            s.heard(&[&k[..], &[0; 30]].concat(), 2, "x", 1).unwrap();
        }
        let nodes = s.nodes().unwrap();
        assert!(resolve(&nodes, "A3").is_none());
        assert!(resolve(&nodes, "A302").is_some() && resolve(&nodes, "2F").is_some());
        assert!(resolve(&nodes, "77").is_none());
    }

    #[test]
    fn unknown_words_show_help() {
        assert_eq!(Query::parse("7d hubs"), Some(Query { kind: Kind::Hubs, hours: 168 }));
        assert_eq!(Query::parse("help"), None);
        assert_eq!(Query::parse("'; drop table obs"), None);
    }
}
