//! Reading the log files (`mmux logs`, the daemon's `logs.read`).
//!
//! ```text
//!  Filter (wire) ─compile─► Matcher: components · since/until (ts strings) · min level · grep (regex) · target prefix
//!  tail(dir, m, n)  ─► every component: files newest → oldest until n matches (or older than since)
//!                      merged by ts, last n ─► (records, Cursor at the end of each live file)
//!  poll(dir, m, cur) ─► complete lines after the cursor (a rotated file is finished first,
//!                      found by inode), bounded by records and bytes ─► (records, more)
//! ```
//!
//! The cursor is plain data (component → inode + offset), so a remote follower
//! holds it and the daemon keeps no state per reader.

use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{rotate, Component, RECORD_KEYS};

/// One record (a JSON object as written).
pub type Record = Map<String, Value>;

/// What to read (the wire form of `logs.read{filter}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// Component names (`mmuxd`, `app`, `cli`, `relay`); empty = all.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    /// Records at or after this ts (fixed-width RFC 3339 UTC, [`crate::time::parse_bound`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Records before this ts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// Minimum level (`trace` … `error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Regex over the message and field values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grep: Option<String>,
    /// Target prefix (`mmuxd::apps` matches `mmuxd::apps::jobs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// A compiled [`Filter`].
#[derive(Debug, Clone)]
pub struct Matcher {
    comps: Vec<Component>,
    since: Option<String>,
    until: Option<String>,
    min: u8,
    grep: Option<Regex>,
    target: Option<String>,
}

/// `trace` 0 … `error` 4 (unknown: 2, as info).
pub fn level_rank(s: &str) -> u8 {
    match s {
        "trace" | "TRACE" => 0,
        "debug" | "DEBUG" => 1,
        "warn" | "WARN" | "warning" => 3,
        "error" | "ERROR" => 4,
        _ => 2,
    }
}

impl Filter {
    pub fn compile(&self) -> Result<Matcher, String> {
        let mut comps = Vec::new();
        for c in &self.components {
            comps.push(Component::parse(c).ok_or_else(|| format!("unknown component {c:?} (mmuxd, app, cli, relay)"))?);
        }
        if comps.is_empty() {
            comps = Component::ALL.to_vec();
        }
        comps.sort();
        comps.dedup();
        let min = match self.level.as_deref() {
            None | Some("") => 0,
            Some(l) => crate::parse_level(l).map(|l| level_rank(&l.to_string().to_ascii_lowercase())).ok_or_else(|| format!("unknown level {l:?} (trace, debug, info, warn, error)"))?,
        };
        let grep = match self.grep.as_deref().filter(|g| !g.is_empty()) {
            Some(g) => Some(Regex::new(g).map_err(|e| format!("--grep {g:?}: {e}"))?),
            None => None,
        };
        Ok(Matcher { comps, since: self.since.clone(), until: self.until.clone(), min, grep, target: self.target.clone().filter(|t| !t.is_empty()) })
    }
}

fn s<'a>(r: &'a Record, k: &str) -> &'a str { r.get(k).and_then(Value::as_str).unwrap_or("") }

impl Matcher {
    pub fn components(&self) -> &[Component] { &self.comps }

    pub fn matches(&self, r: &Record) -> bool {
        let ts = s(r, "ts");
        if self.since.as_deref().is_some_and(|b| ts < b) || self.until.as_deref().is_some_and(|b| ts >= b) {
            return false;
        }
        if level_rank(s(r, "level")) < self.min {
            return false;
        }
        if let Some(t) = &self.target {
            let tg = s(r, "target");
            if !(tg == t || tg.starts_with(&format!("{t}::")) || tg.starts_with(&format!("{t}."))) {
                return false;
            }
        }
        if let Some(g) = &self.grep {
            let hit = g.is_match(s(r, "msg")) || r.iter().any(|(k, v)| !matches!(k.as_str(), "ts" | "level" | "msg" | "pid" | "version") && v.as_str().is_some_and(|v| g.is_match(v)));
            if !hit {
                return false;
            }
        }
        true
    }
}

/// Where a reader stands in one component's live file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pos {
    pub ino: u64,
    pub off: u64,
}

/// Component name → position (the wire form of `logs.read{cursor}`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cursor(pub BTreeMap<String, Pos>);

fn parse_lines(text: &str, m: &Matcher, out: &mut Vec<Record>) {
    for l in text.lines() {
        if l.is_empty() {
            continue;
        }
        if let Ok(Value::Object(r)) = serde_json::from_str::<Value>(l) {
            if m.matches(&r) {
                out.push(r);
            }
        }
    }
}

/// `text` up to (and including) its last newline.
fn complete(bytes: &[u8]) -> &[u8] { bytes.iter().rposition(|b| *b == b'\n').map_or(&bytes[..0], |i| &bytes[..=i]) }

/// The last `n` matching records (`0` = all) across the matcher's components,
/// oldest first, and a cursor at the end of every live file.
pub fn tail(dir: &Path, m: &Matcher, n: usize) -> (Vec<Record>, Cursor) {
    let mut all = Vec::new();
    let mut cur = Cursor::default();
    for c in m.components() {
        let live = c.file(dir);
        let files = rotate::files(&live);
        let mut got: Vec<Record> = Vec::new();
        let mut pos = Pos::default();
        for f in files.iter().rev() {
            let Ok(bytes) = std::fs::read(f) else { continue };
            let bytes = complete(&bytes);
            if *f == live {
                pos = Pos { ino: std::fs::metadata(f).map_or(0, |md| md.ino()), off: bytes.len() as u64 };
            }
            let mut v = Vec::new();
            parse_lines(&String::from_utf8_lossy(bytes), m, &mut v);
            v.append(&mut got);
            got = v;
            let first_ts = String::from_utf8_lossy(bytes.split(|b| *b == b'\n').next().unwrap_or_default()).into_owned();
            let older = m.since.as_deref().is_some_and(|since| serde_json::from_str::<Value>(&first_ts).ok().and_then(|r| r.get("ts").and_then(Value::as_str).map(|t| t < since)).unwrap_or(false));
            if older || (n > 0 && m.since.is_none() && got.len() >= n) {
                break;
            }
        }
        cur.0.insert(c.name().to_owned(), pos);
        all.append(&mut got);
    }
    sort(&mut all);
    if n > 0 && all.len() > n {
        all.drain(..all.len() - n);
    }
    (all, cur)
}

/// A cursor at the start of what a range read needs: per component, the newest file whose
/// first record is before `since` (older files hold nothing in range), else the oldest file.
/// [`poll`] from it pages through the range in order.
pub fn start_cursor(dir: &Path, m: &Matcher) -> Cursor {
    let mut cur = Cursor::default();
    for c in m.components() {
        let files = rotate::files(&c.file(dir));
        let first_ts = |f: &Path| -> Option<String> {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(std::fs::File::open(f).ok()?), &mut line).ok()?;
            serde_json::from_str::<Value>(&line).ok()?.get("ts")?.as_str().map(str::to_owned)
        };
        let start = match m.since.as_deref() {
            Some(since) => files.iter().rev().find(|f| first_ts(f).is_some_and(|t| t.as_str() < since)).or(files.first()),
            None => files.first(),
        };
        let pos = start.and_then(|f| std::fs::metadata(f).ok()).map_or(Pos::default(), |md| Pos { ino: md.ino(), off: 0 });
        cur.0.insert(c.name().to_owned(), pos);
    }
    cur
}

/// Keep the newest records that fit in `max_bytes` of JSON → (records, dropped any).
pub fn fit(mut v: Vec<Record>, max_bytes: usize) -> (Vec<Record>, bool) {
    let mut total = 0usize;
    let mut keep = v.len();
    for (i, r) in v.iter().enumerate().rev() {
        total += serde_json::to_vec(r).map_or(0, |b| b.len()) + 2;
        if total > max_bytes {
            keep = v.len() - 1 - i;
            break;
        }
    }
    let dropped = keep < v.len();
    let cut = v.len() - keep;
    v.drain(..cut);
    (v, dropped)
}

/// Order by `ts` (stable: one file's order is kept for equal stamps).
pub fn sort(v: &mut [Record]) { v.sort_by(|a, b| s(a, "ts").cmp(s(b, "ts"))); }

/// Read `f` from `off`: at most `max` bytes of complete lines → (bytes consumed, records).
fn read_from(f: &Path, off: u64, max: u64, m: &Matcher, room: usize, out: &mut Vec<Record>) -> (u64, bool) {
    let Ok(mut file) = std::fs::File::open(f) else { return (0, false) };
    if file.seek(SeekFrom::Start(off)).is_err() {
        return (0, false);
    }
    let mut buf = Vec::new();
    let _ = (&mut file).take(max).read_to_end(&mut buf);
    let hit_limit = buf.len() as u64 >= max;
    let mut body = complete(&buf);
    if body.is_empty() && hit_limit {
        body = &buf[..]; // one line longer than the whole budget: skip it
    }
    let mut used = 0u64;
    let mut more = hit_limit;
    for line in body.split_inclusive(|b| *b == b'\n') {
        if out.len() >= room {
            more = true;
            break;
        }
        used += line.len() as u64;
        parse_lines(&String::from_utf8_lossy(line), m, out);
    }
    (used, more)
}

/// New matching records after `cur` (which advances), oldest first: at most
/// `max_records` and about `max_bytes` of file read. `more` = stopped at a bound.
/// Files rotated since the last call are finished first (found by inode, oldest first).
pub fn poll(dir: &Path, m: &Matcher, cur: &mut Cursor, max_records: usize, max_bytes: u64) -> (Vec<Record>, bool) {
    let (max_records, max_bytes) = (max_records.max(1), max_bytes.max(4096));
    let mut out = Vec::new();
    let mut more = false;
    let mut budget = max_bytes;
    for c in m.components() {
        let live = c.file(dir);
        let files: Vec<(std::path::PathBuf, u64, u64)> = rotate::files(&live).into_iter().filter_map(|f| std::fs::metadata(&f).ok().map(|md| (f, md.ino(), md.len()))).collect();
        let mut pos = cur.0.get(c.name()).copied().unwrap_or_default();
        let start = if pos.ino == 0 {
            files.iter().position(|(f, _, _)| *f == live)
        } else {
            // where we were; gone entirely (rotated out): the oldest file still there
            Some(files.iter().position(|(_, ino, _)| *ino == pos.ino).unwrap_or_else(|| {
                pos.off = 0;
                0
            }))
        };
        let Some(start) = start else {
            cur.0.insert(c.name().to_owned(), Pos::default());
            continue;
        };
        for (i, (f, ino, len)) in files.iter().enumerate().skip(start) {
            let mut off = if i == start && pos.ino == *ino { pos.off } else { 0 };
            if off > *len {
                off = 0; // truncated in place
            }
            pos = Pos { ino: *ino, off };
            if budget == 0 || out.len() >= max_records {
                more = true;
                break;
            }
            let (used, stopped) = read_from(f, off, budget, m, max_records, &mut out);
            budget = budget.saturating_sub(used);
            pos.off += used;
            if stopped {
                more = true;
                break;
            }
        }
        cur.0.insert(c.name().to_owned(), pos);
    }
    sort(&mut out);
    (out, more)
}

// ------------------------------------------------------------------ display

/// One record as a terminal line: `12-09 09:44:01.123  WARN mmuxd  target: msg  k=v …`,
/// `[node] ` first when `node` is given; ANSI colours when `color`. A backtrace follows on its own lines.
pub fn pretty(r: &Record, color: bool, node: Option<&str>) -> String {
    let paint = |code: &str, t: &str| if color { format!("\x1b[{code}m{t}\x1b[0m") } else { t.to_owned() };
    let level = s(r, "level");
    let lv = match level {
        "error" => paint("31;1", "ERROR"),
        "warn" => paint("33", " WARN"),
        "info" => paint("32", " INFO"),
        "debug" => paint("34", "DEBUG"),
        _ => paint("2", "TRACE"),
    };
    let mut line = String::new();
    if let Some(n) = node {
        line.push_str(&paint("36", &format!("[{n}] ")));
    }
    line.push_str(&paint("2", &crate::time::local_short(s(r, "ts"))));
    line.push(' ');
    line.push_str(&lv);
    line.push(' ');
    line.push_str(&format!("{:<5}", s(r, "component")));
    line.push(' ');
    line.push_str(&paint("2", &format!("{}:", s(r, "target"))));
    line.push(' ');
    line.push_str(s(r, "msg"));
    let mut tail = String::new();
    for (k, v) in r {
        if RECORD_KEYS.contains(&k.as_str()) || k == "spans" || k == "backtrace" {
            continue;
        }
        let v = match v {
            Value::String(x) => x.clone(),
            o => o.to_string(),
        };
        line.push_str(&format!("  {}{}", paint("2", &format!("{k}=")), v));
    }
    if let Some(bt) = r.get("backtrace").and_then(Value::as_str) {
        tail = format!("\n{}", bt.trim_end());
    }
    line.push_str(&tail);
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rec(ts_ms: u64, comp: &str, level: &str, target: &str, msg: &str) -> String {
        let mut v = json!({"ts": crate::time::rfc3339_ms(ts_ms), "level": level, "component": comp, "target": target, "msg": msg, "pid": 1, "node": "n", "version": "0"});
        v["k"] = json!(msg.len());
        format!("{v}\n")
    }

    fn write(dir: &Path, name: &str, lines: &[String]) { std::fs::write(dir.join(name), lines.concat()).unwrap(); }

    fn msgs(v: &[Record]) -> Vec<String> { v.iter().map(|r| s(r, "msg").to_owned()).collect() }

    fn all() -> Matcher { Filter::default().compile().unwrap() }

    #[test]
    fn filter_by_level_target_grep_time_and_component() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "mmuxd.jsonl", &[rec(1_000, "mmuxd", "debug", "mmuxd::bus", "routed a"), rec(2_000, "mmuxd", "warn", "mmuxd::apps::jobs", "job late"), rec(3_000, "mmuxd", "error", "mmuxd::apps", "crash loop beta")]);
        write(d.path(), "cli.jsonl", &[rec(2_500, "cli", "warn", "mmux_cli", "unreachable beta")]);
        let f = |f: Filter| msgs(&tail(d.path(), &f.compile().unwrap(), 0).0);
        assert_eq!(f(Filter::default()), ["routed a", "job late", "unreachable beta", "crash loop beta"], "merged by ts");
        assert_eq!(f(Filter { level: Some("warn".into()), ..Default::default() }), ["job late", "unreachable beta", "crash loop beta"]);
        assert_eq!(f(Filter { target: Some("mmuxd::apps".into()), ..Default::default() }), ["job late", "crash loop beta"]);
        assert_eq!(f(Filter { target: Some("mmuxd::app".into()), ..Default::default() }), Vec::<String>::new(), "prefix by path segment");
        assert_eq!(f(Filter { grep: Some("beta$".into()), ..Default::default() }), ["unreachable beta", "crash loop beta"]);
        assert_eq!(f(Filter { components: vec!["cli".into()], ..Default::default() }), ["unreachable beta"]);
        let since = Some(crate::time::rfc3339_ms(2_000));
        let until = Some(crate::time::rfc3339_ms(3_000));
        assert_eq!(f(Filter { since, until, ..Default::default() }), ["job late", "unreachable beta"]);
        assert!(Filter { components: vec!["nope".into()], ..Default::default() }.compile().is_err());
        assert!(Filter { grep: Some("(".into()), ..Default::default() }.compile().is_err());
        assert!(Filter { level: Some("loud".into()), ..Default::default() }.compile().is_err());
    }

    #[test]
    fn tail_reads_across_rotated_files_in_order() {
        let d = tempfile::tempdir().unwrap();
        let live = d.path().join("mmuxd.jsonl");
        let mut r = rotate::Rotator::new(live.clone(), 1024, 4);
        for i in 0..40u64 {
            r.write_line(rec(10_000 + i, "mmuxd", "info", "t", &format!("m{i:02}")).as_bytes()).unwrap();
        }
        assert!(rotate::files(&live).len() > 1, "rotated");
        let (v, _) = tail(d.path(), &all(), 0);
        let first: usize = msgs(&v)[0][1..].parse().unwrap();
        let want: Vec<String> = (first..40).map(|i| format!("m{i:02}")).collect();
        assert_eq!(msgs(&v), want, "everything still on disk, oldest first");
        let (v, _) = tail(d.path(), &all(), 15);
        assert_eq!(msgs(&v), (25..40).map(|i| format!("m{i:02}")).collect::<Vec<_>>(), "last n reach into rotated files");
    }

    #[test]
    fn poll_follows_appends_and_rotation_without_loss_or_repeat() {
        let d = tempfile::tempdir().unwrap();
        let live = d.path().join("app.jsonl");
        let mut r = rotate::Rotator::new(live.clone(), 2048, 5);
        r.write_line(rec(1, "app", "info", "t", "before").as_bytes()).unwrap();
        let m = all();
        let (v, mut cur) = tail(d.path(), &m, 10);
        assert_eq!(msgs(&v), ["before"]);
        let (v, more) = poll(d.path(), &m, &mut cur, 100, 1 << 20);
        assert!(v.is_empty() && !more);
        // a partial line is not consumed until its newline arrives
        std::fs::OpenOptions::new().append(true).open(&live).map(|mut f| std::io::Write::write_all(&mut f, b"{\"ts\":\"x\"")).unwrap().unwrap_or(());
        let (v, _) = poll(d.path(), &m, &mut cur, 100, 1 << 20);
        assert!(v.is_empty());
        std::fs::OpenOptions::new().append(true).open(&live).map(|mut f| std::io::Write::write_all(&mut f, b",\"msg\":\"joined\"}\n")).unwrap().unwrap_or(());
        let (v, _) = poll(d.path(), &m, &mut cur, 100, 1 << 20);
        assert_eq!(msgs(&v), ["joined"]);
        // many lines across several rotations, pulled in small batches
        let mut r = rotate::Rotator::new(live.clone(), 2048, 5);
        for i in 0..30u64 {
            r.write_line(rec(100 + i, "app", "info", "t", &format!("f{i:02}")).as_bytes()).unwrap();
        }
        let mut got = Vec::new();
        loop {
            let (v, more) = poll(d.path(), &m, &mut cur, 4, 1 << 20);
            assert!(v.len() <= 4, "bounded batch");
            got.extend(msgs(&v));
            if !more && v.is_empty() {
                break;
            }
        }
        assert_eq!(got, (0..30).map(|i| format!("f{i:02}")).collect::<Vec<_>>());
    }

    #[test]
    fn range_reads_page_from_the_right_file() {
        let d = tempfile::tempdir().unwrap();
        let live = d.path().join("mmuxd.jsonl");
        let mut r = rotate::Rotator::new(live.clone(), 1024, 10);
        for i in 0..40u64 {
            r.write_line(rec(1_000 + i, "mmuxd", "info", "t", &format!("m{i:02}")).as_bytes()).unwrap();
        }
        let m = Filter { since: Some(crate::time::rfc3339_ms(1_000 + 31)), ..Default::default() }.compile().unwrap();
        let mut cur = start_cursor(d.path(), &m);
        let start_ino = cur.0["mmuxd"].ino;
        assert_ne!(start_ino, rotate::files(&live).iter().map(|f| std::fs::metadata(f).unwrap().ino()).next().unwrap(), "skips files wholly before since");
        let mut got = Vec::new();
        loop {
            let (v, more) = poll(d.path(), &m, &mut cur, 3, 1 << 20);
            got.extend(msgs(&v));
            if !more {
                break;
            }
        }
        assert_eq!(got, (31..40).map(|i| format!("m{i:02}")).collect::<Vec<_>>());
    }

    #[test]
    fn fit_keeps_the_newest() {
        let v: Vec<Record> = (0..10).map(|i| serde_json::from_str(&rec(i, "cli", "info", "t", &format!("x{i}"))).unwrap()).collect();
        let one = serde_json::to_vec(&v[0]).unwrap().len() + 2;
        let (k, dropped) = fit(v.clone(), one * 3 + 1);
        assert!(dropped);
        assert_eq!(msgs(&k), ["x7", "x8", "x9"]);
        assert_eq!(fit(v, usize::MAX).0.len(), 10);
    }

    #[test]
    fn pretty_line() {
        let r: Record = serde_json::from_str(r#"{"ts":"2025-12-09T16:44:01.123Z","level":"warn","component":"mmuxd","target":"mmuxd::apps","msg":"late","pid":1,"node":"n","version":"0","app":"echo","spans":"a"}"#).unwrap();
        let l = pretty(&r, false, Some("forge"));
        assert!(l.starts_with("[forge] "), "{l}");
        assert!(l.contains(" WARN mmuxd mmuxd::apps: late  app=echo"), "{l}");
        assert!(!l.contains("pid=") && !l.contains("spans="), "{l}");
        assert!(pretty(&r, true, None).contains("\x1b[33m"));
    }
}
