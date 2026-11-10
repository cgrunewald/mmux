//! Timestamps of log records: RFC 3339 UTC with milliseconds, always the same
//! width (`2026-12-09T16:44:01.123Z`), so they order as strings.

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }

/// `ms` since the epoch as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
pub fn rfc3339_ms(ms: u64) -> String {
    let secs = ms / 1000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil_from_days(days as i64);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, ms % 1000)
}

/// Days since 1970-01-01 → (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// A `--since` / `--until` value → the record timestamp it bounds (same fixed format):
/// a duration back from `now_ms` (`30s`, `10m`, `2h`, `1d`, `1w`), an RFC 3339 time
/// (`2026-12-09T09:44:00-07:00`, `…Z`), or a civil date/time in the local zone
/// (`2026-12-09`, `2026-12-09 09:44`, `2026-12-09T09:44:00`).
pub fn parse_bound(s: &str, now_ms: u64) -> Result<String, String> {
    let s = s.trim();
    if let Some(ms) = parse_ago(s) {
        return Ok(rfc3339_ms(now_ms.saturating_sub(ms)));
    }
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Ok(rfc3339_ms(t.as_millisecond().max(0) as u64));
    }
    let civil = s.replacen(' ', "T", 1);
    let dt = civil.parse::<jiff::civil::DateTime>().or_else(|_| civil.parse::<jiff::civil::Date>().map(|d| d.to_datetime(jiff::civil::Time::midnight())));
    match dt {
        Ok(dt) => {
            let z = dt.to_zoned_datetime(jiff::tz::TimeZone::system()).map_err(|e| format!("{s}: {e}"))?;
            Ok(rfc3339_ms(z.timestamp().as_millisecond().max(0) as u64))
        }
        Err(_) => Err(format!("{s:?}: want a duration (30s, 10m, 2h, 1d) or a time (2026-12-09T09:44:00Z, 2026-12-09 09:44)")),
    }
}

fn parse_ago(s: &str) -> Option<u64> {
    let unit = s.chars().last()?;
    let n: u64 = s[..s.len() - unit.len_utf8()].parse().ok()?;
    let k = match unit {
        's' => 1_000,
        'm' => 60_000,
        'h' => 3_600_000,
        'd' => 86_400_000,
        'w' => 7 * 86_400_000,
        _ => return None,
    };
    Some(n.saturating_mul(k))
}

/// A record timestamp shown in the local zone: `12-09 09:44:01.123`. Unparsable: as is.
pub fn local_short(ts: &str) -> String {
    match ts.parse::<jiff::Timestamp>() {
        Ok(t) => {
            let z = t.to_zoned_datetime(jiff::tz::TimeZone::system());
            format!("{:02}-{:02} {:02}:{:02}:{:02}.{:03}", z.month(), z.day(), z.hour(), z.minute(), z.second(), z.millisecond())
        }
        Err(_) => ts.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_is_fixed_width_utc() {
        assert_eq!(rfc3339_ms(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339_ms(1_765_298_641_123), "2025-12-09T16:44:01.123Z");
        assert_eq!(rfc3339_ms(951_782_400_005), "2000-02-29T00:00:00.005Z");
        let a = rfc3339_ms(1_000);
        let b = rfc3339_ms(10_000_000_000_000);
        assert_eq!(a.len(), b.len());
        assert!(a < b, "string order = time order");
    }

    #[test]
    fn bounds_parse_durations_and_times() {
        let now = 1_765_298_641_123;
        assert_eq!(parse_bound("10m", now).unwrap(), rfc3339_ms(now - 600_000));
        assert_eq!(parse_bound("1d", now).unwrap(), rfc3339_ms(now - 86_400_000));
        assert_eq!(parse_bound("2025-12-09T16:44:01.123Z", now).unwrap(), "2025-12-09T16:44:01.123Z");
        assert_eq!(parse_bound("2025-12-09T09:44:01-07:00", now).unwrap(), "2025-12-09T16:44:01.000Z");
        assert!(parse_bound("2025-12-09", now).is_ok());
        assert!(parse_bound("2025-12-09 09:44", now).is_ok());
        assert!(parse_bound("yesterday", now).is_err());
    }
}
