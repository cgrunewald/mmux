//! Scheduled jobs (`[roles.<r>] schedule = {…}` + `run = {…}`): the cron grammar, next-fire
//! times in a time zone, deterministic per-machine jitter and the plain-words text the consent
//! sheet shows. Pure: callers pass every instant (no clock here).
//!
//! ```text
//!  "0 3 * * *" / "@daily" / "@every 15m" ──parse──► Cron
//!  Cron.next_after(after_ms, tz) ──► the first fire strictly after `after_ms` (wall ms)
//!     civil candidates in tz, in order ──► compatible disambiguation:
//!       gap  (02:30 on a spring-forward day) ──► the same wall clock + the jump (03:30), once
//!       fold (01:30 on a fall-back day)      ──► the first 01:30 only
//!  jitter_offset_ms(app, role, node, max) ──► sha256 → [0, max] in whole seconds (same on every call)
//!  describe(cron, tz) ──► "every day at 03:00 local"
//! ```
//!
//! Grammar: five fields `minute hour day-of-month month day-of-week`, each `*`, `n`, `a-b`,
//! `*/s`, `a-b/s`, `a/s` (a to the field's max) or a comma list of those; months `jan`–`dec`,
//! weekdays `sun`–`sat` (0 and 7 are Sunday). When both day fields are restricted a day matches
//! either (classic cron). Macros: `@yearly`/`@annually`, `@monthly`, `@weekly`, `@daily`/`@midnight`,
//! `@hourly`, and `@every <duration>` (≥ 1m; fires on multiples of the duration since the Unix
//! epoch, so every machine agrees on the slots).

use jiff::{
    civil::{Date, DateTime, Time},
    Timestamp,
};

pub use jiff::tz::TimeZone;

/// `@every` minimum.
pub const MIN_EVERY_MS: u64 = 60_000;
/// How far ahead [`Cron::next_after`] looks before giving up (a `30 2 31 2 *` never fires).
const HORIZON_DAYS: i32 = 366 * 5;

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const DAY_NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTH_NAMES: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// A parsed schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cron {
    /// Five cron fields.
    Fields(Fields),
    /// `@every <duration>`: every `ms`, on multiples of it since the epoch.
    Every(u64),
}

/// The five fields as bit sets (bit n = value n allowed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fields {
    pub minute: u64,
    pub hour: u32,
    /// Bits 1..=31.
    pub dom: u32,
    /// Bits 1..=12.
    pub month: u16,
    /// Bits 0..=6 (Sunday = 0).
    pub dow: u8,
    /// The field was `*` (or `*/1`): unrestricted for the day-of-month / day-of-week rule.
    pub dom_star: bool,
    pub dow_star: bool,
}

fn bits(lo: u32, hi: u32, step: u32) -> u64 { (lo..=hi).step_by(step as usize).fold(0u64, |b, v| b | (1u64 << v)) }

fn value(s: &str, names: Option<&[&str]>, base: u32) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        return Some(n);
    }
    let l = s.to_ascii_lowercase();
    names?.iter().position(|n| *n == l).map(|i| i as u32 + base)
}

/// One field: `(bits, star)`.
fn field(s: &str, what: &str, lo: u32, hi: u32, names: Option<&[&str]>, base: u32) -> Result<(u64, bool), String> {
    let mut out = 0u64;
    let mut star = false;
    if s.is_empty() {
        return Err(format!("empty {what} field"));
    }
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => {
                let st: u32 = st.parse().map_err(|_| format!("bad step `{st}` in {what} `{part}`"))?;
                if st == 0 {
                    return Err(format!("step 0 in {what} `{part}`"));
                }
                (r, Some(st))
            }
            None => (part, None),
        };
        let (a, b) = if range == "*" {
            if step.is_none_or(|s| s == 1) && s.split(',').count() == 1 {
                star = true;
            }
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            let a = value(a, names, base).ok_or_else(|| format!("bad {what} `{a}` in `{part}`"))?;
            let b = value(b, names, base).ok_or_else(|| format!("bad {what} `{b}` in `{part}`"))?;
            (a, b)
        } else {
            let a = value(range, names, base).ok_or_else(|| format!("bad {what} `{range}`"))?;
            // `a/s` = from a to the field's max
            (a, if step.is_some() { hi } else { a })
        };
        if a < lo || b > hi || a > b {
            return Err(format!("{what} `{part}` is out of range ({lo}-{hi})"));
        }
        out |= bits(a, b, step.unwrap_or(1));
    }
    Ok((out, star))
}

/// Parse a schedule (see the module docs for the grammar).
pub fn parse(s: &str) -> Result<Cron, String> {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix("@every") {
        let d = rest.trim();
        let ms = crate::manifest::parse_duration_ms(d).ok_or_else(|| format!("bad duration `{d}` in `{s}` (want e.g. \"15m\", \"2h\")"))?;
        if ms < MIN_EVERY_MS {
            return Err(format!("`{s}` is shorter than 1m"));
        }
        return Ok(Cron::Every(ms));
    }
    let expanded = match s {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        m if m.starts_with('@') => return Err(format!("unknown macro `{m}` (@yearly, @monthly, @weekly, @daily, @hourly, @every <duration>)")),
        other => other,
    };
    let f: Vec<&str> = expanded.split_whitespace().collect();
    if f.len() != 5 {
        return Err(format!("`{s}` has {} fields; want 5 (minute hour day-of-month month day-of-week) or a macro like @daily", f.len()));
    }
    let (minute, _) = field(f[0], "minute", 0, 59, None, 0)?;
    let (hour, _) = field(f[1], "hour", 0, 23, None, 0)?;
    let (dom, dom_star) = field(f[2], "day-of-month", 1, 31, None, 0)?;
    let (month, _) = field(f[3], "month", 1, 12, Some(&MONTHS), 1)?;
    let (dow, dow_star) = field(f[4], "day-of-week", 0, 7, Some(&DAYS), 0)?;
    let dow = (dow | (dow >> 7)) & 0x7f; // 7 = Sunday
    Ok(Cron::Fields(Fields { minute, hour: hour as u32, dom: dom as u32, month: month as u16, dow: dow as u8, dom_star, dow_star }))
}

impl Fields {
    fn day_ok(&self, d: Date) -> bool {
        if self.month & (1 << d.month()) == 0 {
            return false;
        }
        let dom = self.dom & (1 << d.day()) != 0;
        let dow = self.dow & (1 << d.weekday().to_sunday_zero_offset()) != 0;
        match (self.dom_star, self.dow_star) {
            (false, false) => dom || dow,
            _ => dom && dow,
        }
    }
}

/// A time zone: `"local"` (or none) = this machine's, else an IANA name.
pub fn time_zone(name: Option<&str>) -> Result<TimeZone, String> {
    match name.map(str::trim) {
        None | Some("") | Some("local") => Ok(TimeZone::system()),
        Some(n) => TimeZone::get(n).map_err(|_| format!("unknown time zone `{n}` (want \"local\" or an IANA name like \"America/Denver\")")),
    }
}

impl Cron {
    /// The first fire strictly after `after_ms` (Unix ms), as Unix ms; `None` when there is none
    /// within five years (e.g. February 31st).
    pub fn next_after(&self, after_ms: i64, tz: &TimeZone) -> Option<i64> {
        let f = match self {
            Cron::Every(ms) => {
                let ms = *ms as i64;
                return Some(after_ms.div_euclid(ms) * ms + ms);
            }
            Cron::Fields(f) => f,
        };
        let after = Timestamp::from_millisecond(after_ms).ok()?;
        let start = tz.to_datetime(after);
        let mut day = start.date();
        for _ in 0..HORIZON_DAYS {
            if f.day_ok(day) {
                for h in 0..24u8 {
                    if f.hour & (1 << h) == 0 {
                        continue;
                    }
                    for m in 0..60u8 {
                        if f.minute & (1 << m) == 0 {
                            continue;
                        }
                        let dt = DateTime::from_parts(day, Time::new(h as i8, m as i8, 0, 0).ok()?);
                        if dt <= start {
                            continue;
                        }
                        // gap → shifted forward by the jump; fold → the earlier instant
                        let ts = tz.to_ambiguous_timestamp(dt).compatible().ok()?.as_millisecond();
                        if ts > after_ms {
                            return Some(ts);
                        }
                    }
                }
            }
            day = day.tomorrow().ok()?;
        }
        None
    }

    /// The shortest gap between two fires (UTC, from a fixed start): what `jitter` may not exceed.
    pub fn min_period_ms(&self) -> u64 {
        if let Cron::Every(ms) = self {
            return *ms;
        }
        let tz = TimeZone::UTC;
        let mut t = 1_735_689_600_000i64; // 2025-01-01T00:00Z
        let mut best = u64::MAX;
        let mut prev = None;
        for _ in 0..64 {
            let Some(n) = self.next_after(t, &tz) else { break };
            if let Some(p) = prev {
                best = best.min((n - p) as u64);
            }
            prev = Some(n);
            t = n;
        }
        best
    }

    /// Plain words: `every day at 03:00`, `every 15 minutes`, `every Monday at 09:30`,
    /// `every hour at :30`. Times are wall-clock times in the schedule's zone; the caller
    /// adds the zone ([`describe`]).
    pub fn words(&self) -> (String, String, bool) {
        match self {
            Cron::Every(ms) => (format!("every {}", dur_words(*ms)), String::new(), false),
            Cron::Fields(f) => f.words(),
        }
    }
}

fn list(b: u64, lo: u32, hi: u32) -> Vec<u32> { (lo..=hi).filter(|v| b & (1u64 << v) != 0).collect() }

/// `Some(step)` when `b` is exactly `lo, lo+step, …` up to `hi` with step ≥ 2 starting at `lo`.
fn even_step(b: u64, lo: u32, hi: u32) -> Option<u32> {
    let v = list(b, lo, hi);
    if v.len() < 2 || v[0] != lo {
        return None;
    }
    let s = v[1] - v[0];
    (s >= 2 && v.windows(2).all(|w| w[1] - w[0] == s) && hi - v[v.len() - 1] < s).then_some(s)
}

/// Consecutive runs as `a–b`, else names joined.
fn spans(v: &[u32], name: impl Fn(u32) -> String) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < v.len() {
        let mut j = i;
        while j + 1 < v.len() && v[j + 1] == v[j] + 1 {
            j += 1;
        }
        if j >= i + 2 {
            out.push(format!("{}–{}", name(v[i]), name(v[j])));
        } else {
            out.extend(v[i..=j].iter().map(|x| name(*x)));
        }
        i = j + 1;
    }
    out.join(", ")
}

/// `90s`, `15 minutes`, `2 hours`, `1 day`.
pub fn dur_words(ms: u64) -> String {
    let unit = |n: u64, u: &str| if n == 1 { u.to_owned() } else { format!("{n} {u}s") };
    match ms {
        m if m % 86_400_000 == 0 => unit(m / 86_400_000, "day"),
        m if m % 3_600_000 == 0 => unit(m / 3_600_000, "hour"),
        m if m % 60_000 == 0 => unit(m / 60_000, "minute"),
        m => unit(m / 1000, "second"),
    }
}

impl Fields {
    /// `(words, " in Jan, Jul" or "", has_clock_time)`: has_clock_time = the words name a
    /// wall-clock time (the zone matters; it goes between the two).
    fn words(&self) -> (String, String, bool) {
        let mins = list(self.minute, 0, 59);
        let hours = list(self.hour as u64, 0, 23);
        let all_min = mins.len() == 60;
        let all_hour = hours.len() == 24;
        let (time, clock, daily_prefix) = if all_min && all_hour {
            ("every minute".to_owned(), false, false)
        } else if all_hour {
            match (even_step(self.minute, 0, 59), mins.as_slice()) {
                (Some(s), _) => (format!("every {s} minutes"), false, false),
                (None, [m]) => (format!("every hour at :{m:02}"), false, false),
                _ => (format!("every hour at :{}", mins.iter().map(|m| format!("{m:02}")).collect::<Vec<_>>().join(", :")), false, false),
            }
        } else if let (Some(s), [m]) = (even_step(self.hour as u64, 0, 23), mins.as_slice()) {
            (format!("every {s} hours at :{m:02}"), false, false)
        } else if hours.len() * mins.len() <= 6 && !all_min {
            let mut ts = Vec::new();
            for h in &hours {
                for m in &mins {
                    ts.push(format!("{h:02}:{m:02}"));
                }
            }
            (format!("at {}", ts.join(", ")), true, true)
        } else if all_min {
            (format!("every minute of hours {}", spans(&hours, |h| format!("{h:02}"))), true, false)
        } else {
            (format!("at minutes {} past hours {}", spans(&mins, |m| m.to_string()), spans(&hours, |h| format!("{h:02}"))), true, false)
        };
        let dows = list(self.dow as u64, 0, 6);
        let doms = list(self.dom as u64, 1, 31);
        let months = list(self.month as u64, 1, 12);
        let day = match (self.dom_star, self.dow_star) {
            (true, true) => None,
            (true, false) => Some(match dows.as_slice() {
                [d] => format!("every {}", DAY_NAMES[*d as usize]),
                [1, 2, 3, 4, 5] => "every weekday".to_owned(),
                [0, 6] => "every Saturday and Sunday".to_owned(),
                _ => format!("every {}", spans(&dows, |d| DAY_NAMES[d as usize][..3].to_owned())),
            }),
            (false, true) => Some(format!("on day {} of the month", spans(&doms, |d| d.to_string()))),
            (false, false) => Some(format!("on day {} of the month or every {}", spans(&doms, |d| d.to_string()), spans(&dows, |d| DAY_NAMES[d as usize][..3].to_owned()))),
        };
        let month = (months.len() < 12).then(|| format!(" in {}", spans(&months, |m| MONTH_NAMES[m as usize - 1].to_owned())));
        let out = match day {
            None if daily_prefix => format!("every day {time}"),
            None => time,
            Some(d) if time.starts_with("every") => format!("{time}, {d}"),
            Some(d) => format!("{d} {time}"),
        };
        (out, month.unwrap_or_default(), clock)
    }
}

/// `every day at 03:00 local`, `every 15 minutes`; the zone only when a clock time is named.
pub fn describe(cron: &str, tz: Option<&str>) -> String {
    match parse(cron) {
        Ok(c) => {
            let (w, months, clock) = c.words();
            if clock {
                format!("{w} {}{months}", tz.map(str::trim).filter(|t| !t.is_empty()).unwrap_or("local"))
            } else {
                format!("{w}{months}")
            }
        }
        Err(_) => format!("on cron `{cron}`"),
    }
}

/// `Dec 10 03:02` (wall ms in `tz`), for job tables.
pub fn clock_text(ms: u64, tz: &TimeZone) -> String {
    match Timestamp::from_millisecond(ms as i64) {
        Ok(t) => {
            let dt = tz.to_datetime(t);
            format!("{} {} {:02}:{:02}", MONTH_NAMES[dt.month() as usize - 1], dt.day(), dt.hour(), dt.minute())
        }
        Err(_) => "-".into(),
    }
}

/// The deterministic jitter of one machine's runs of `app`/`role`: `[0, max_ms]` in whole
/// seconds, from sha256(app, role, node). Every daemon computes the same value for itself, and
/// machines spread out over the window instead of all firing at the slot.
pub fn jitter_offset_ms(app: &str, role: &str, node: &str, max_ms: u64) -> u64 {
    let secs = max_ms / 1000;
    if secs == 0 {
        return 0;
    }
    let d = ring::digest::digest(&ring::digest::SHA256, format!("{app}\0{role}\0{node}").as_bytes());
    let mut b = [0u8; 8];
    b.copy_from_slice(&d.as_ref()[..8]);
    (u64::from_be_bytes(b) % (secs + 1)) * 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> i64 { s.parse::<Timestamp>().unwrap().as_millisecond() }
    fn iso(ms: i64) -> String { Timestamp::from_millisecond(ms).unwrap().to_string() }

    #[test]
    fn fields_parse() {
        let Cron::Fields(f) = parse("*/15 9-17 * jan,jul mon-fri").unwrap() else { panic!() };
        assert_eq!(list(f.minute, 0, 59), vec![0, 15, 30, 45]);
        assert_eq!(list(f.hour as u64, 0, 23), (9..=17).collect::<Vec<_>>());
        assert_eq!(list(f.month as u64, 1, 12), vec![1, 7]);
        assert_eq!(list(f.dow as u64, 0, 6), vec![1, 2, 3, 4, 5]);
        assert!(f.dom_star && !f.dow_star);
        let Cron::Fields(f) = parse("5/20 0 1,15 * 7").unwrap() else { panic!() };
        assert_eq!(list(f.minute, 0, 59), vec![5, 25, 45]);
        assert_eq!(list(f.dow as u64, 0, 6), vec![0], "7 is Sunday");
        assert_eq!(parse("@every 15m").unwrap(), Cron::Every(900_000));
        assert_eq!(parse("@daily").unwrap(), parse("0 0 * * *").unwrap());
        for bad in ["", "* * * *", "60 * * * *", "* 24 * * *", "* * 0 * *", "*/0 * * * *", "5-1 * * * *", "* * * foo *", "@sometimes", "@every 10s", "@every x"] {
            assert!(parse(bad).is_err(), "{bad:?} should not parse");
        }
    }

    #[test]
    fn next_fire_utc() {
        let utc = TimeZone::UTC;
        let c = parse("0 3 * * *").unwrap();
        assert_eq!(iso(c.next_after(at("2026-12-09T02:59:59Z"), &utc).unwrap()), "2026-12-09T03:00:00Z");
        assert_eq!(iso(c.next_after(at("2026-12-09T03:00:00Z"), &utc).unwrap()), "2026-12-10T03:00:00Z", "strictly after");
        let c = parse("30 9 * * mon").unwrap();
        assert_eq!(iso(c.next_after(at("2026-12-09T00:00:00Z"), &utc).unwrap()), "2026-12-14T09:30:00Z"); // Wed → Mon
        // both day fields restricted: either matches
        let c = parse("0 0 1 * fri").unwrap();
        assert_eq!(iso(c.next_after(at("2026-12-09T00:00:00Z"), &utc).unwrap()), "2026-12-11T00:00:00Z");
        assert!(parse("0 0 31 2 *").unwrap().next_after(at("2026-01-01T00:00:00Z"), &utc).is_none(), "Feb 31 never comes");
        let e = parse("@every 15m").unwrap();
        assert_eq!(iso(e.next_after(at("2026-12-09T10:07:00Z"), &utc).unwrap()), "2026-12-09T10:15:00Z");
    }

    #[test]
    fn next_fire_in_a_zone_and_across_dst() {
        let den = TimeZone::get("America/Denver").unwrap();
        let c = parse("0 3 * * *").unwrap();
        // 03:00 MST = 10:00Z in winter, 03:00 MDT = 09:00Z in summer
        assert_eq!(iso(c.next_after(at("2026-12-09T00:00:00Z"), &den).unwrap()), "2026-12-09T10:00:00Z");
        assert_eq!(iso(c.next_after(at("2026-07-01T00:00:00Z"), &den).unwrap()), "2026-07-01T09:00:00Z");
        // spring forward (2026-03-08: 02:00 → 03:00 MDT): 02:30 does not exist → 03:30 MDT, once
        let c = parse("30 2 * * *").unwrap();
        let n = c.next_after(at("2026-03-08T00:00:00-07:00"), &den).unwrap();
        assert_eq!(iso(n), "2026-03-08T09:30:00Z", "03:30 MDT");
        assert_eq!(iso(c.next_after(n, &den).unwrap()), "2026-03-09T08:30:00Z", "next day 02:30 MDT");
        // hourly across the gap: 01:30 MST, then 03:30 MDT (the skipped 02:30 lands there once), 04:30
        let h = parse("30 * * * *").unwrap();
        let a = h.next_after(at("2026-03-08T01:00:00-07:00"), &den).unwrap();
        let b = h.next_after(a, &den).unwrap();
        let c3 = h.next_after(b, &den).unwrap();
        assert_eq!([iso(a), iso(b), iso(c3)], ["2026-03-08T08:30:00Z", "2026-03-08T09:30:00Z", "2026-03-08T10:30:00Z"]);
        // fall back (2026-11-01: 02:00 MDT → 01:00 MST): 01:30 happens twice, fires once (the first)
        let c = parse("30 1 * * *").unwrap();
        let n = c.next_after(at("2026-11-01T00:00:00-06:00"), &den).unwrap();
        assert_eq!(iso(n), "2026-11-01T07:30:00Z", "01:30 MDT");
        assert_eq!(iso(c.next_after(n, &den).unwrap()), "2026-11-02T08:30:00Z", "not 01:30 MST the same night");
        let h = parse("30 * * * *").unwrap();
        let a = h.next_after(at("2026-11-01T01:00:00-06:00"), &den).unwrap();
        let b = h.next_after(a, &den).unwrap();
        assert_eq!([iso(a), iso(b)], ["2026-11-01T07:30:00Z", "2026-11-01T09:30:00Z"], "01:30 MDT, then 02:30 MST");
        // another zone, same instant: Berlin 03:00 CET = 02:00Z
        let ber = TimeZone::get("Europe/Berlin").unwrap();
        assert_eq!(iso(parse("0 3 * * *").unwrap().next_after(at("2026-12-09T00:00:00Z"), &ber).unwrap()), "2026-12-09T02:00:00Z");
        assert!(time_zone(Some("Mars/Olympus")).is_err());
        assert!(time_zone(Some("local")).is_ok());
    }

    #[test]
    fn periods() {
        assert_eq!(parse("0 3 * * *").unwrap().min_period_ms(), 86_400_000);
        assert_eq!(parse("*/15 * * * *").unwrap().min_period_ms(), 900_000);
        assert_eq!(parse("0 9,10 * * *").unwrap().min_period_ms(), 3_600_000);
        assert_eq!(parse("@every 2h").unwrap().min_period_ms(), 7_200_000);
    }

    #[test]
    fn jitter_is_deterministic_and_bounded() {
        let a = jitter_offset_ms("backup", "backup", "devbox-1", 300_000);
        assert_eq!(a, jitter_offset_ms("backup", "backup", "devbox-1", 300_000), "same inputs, same offset");
        assert!(a <= 300_000 && a % 1000 == 0);
        let all: std::collections::BTreeSet<u64> = (1..=8).map(|i| jitter_offset_ms("backup", "backup", &format!("devbox-{i}"), 300_000)).collect();
        assert!(all.len() >= 6, "machines spread out: {all:?}");
        assert_eq!(jitter_offset_ms("a", "b", "c", 0), 0);
    }

    #[test]
    fn words() {
        let w = |c: &str| describe(c, Some("local"));
        assert_eq!(w("0 3 * * *"), "every day at 03:00 local");
        assert_eq!(w("@daily"), "every day at 00:00 local");
        assert_eq!(w("*/15 * * * *"), "every 15 minutes");
        assert_eq!(w("@every 15m"), "every 15 minutes");
        assert_eq!(w("@every 1h"), "every hour");
        assert_eq!(w("30 * * * *"), "every hour at :30");
        assert_eq!(w("0 */6 * * *"), "every 6 hours at :00");
        assert_eq!(w("30 9 * * mon"), "every Monday at 09:30 local");
        assert_eq!(w("0 9 * * 1-5"), "every weekday at 09:00 local");
        assert_eq!(describe("0 2 1 * *", Some("Europe/Berlin")), "on day 1 of the month at 02:00 Europe/Berlin");
        assert_eq!(w("0 3,15 * * *"), "every day at 03:00, 15:00 local");
        assert_eq!(w("* * * * *"), "every minute");
        assert_eq!(w("0 0 1 1 *"), "on day 1 of the month at 00:00 local in Jan");
    }
}
