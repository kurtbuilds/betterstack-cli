//! Time arguments: durations like `2h`, `7d`, `1h30m`, and timestamps.

use std::str::FromStr;

use anyhow::{Result, anyhow, bail};
use jiff::{SignedDuration, Timestamp, civil, tz::TimeZone};

/// Parse `90s`, `30m`, `2h`, `7d`, `1w` or a combination such as `1h30m`.
pub fn parse_duration(s: &str) -> Result<SignedDuration> {
    let mut total: i64 = 0;
    let mut digits = String::new();
    for c in s.trim().chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let n: i64 = digits.parse().map_err(|_| anyhow!("bad duration {s:?}: expected e.g. 30m, 2h, 7d"))?;
        digits.clear();
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            'w' => 7 * 86400,
            _ => bail!("bad duration {s:?}: units are s, m, h, d, w"),
        };
        total += n * unit;
    }
    if !digits.is_empty() || total == 0 {
        bail!("bad duration {s:?}: expected e.g. 30m, 2h, 7d");
    }
    Ok(SignedDuration::from_secs(total))
}

/// Parse a point in time: `now`, a duration ago (`2h`, `7d`), an RFC 3339
/// timestamp, or a date / date-time without an offset, taken as UTC.
pub fn parse_when(s: &str, now: Timestamp) -> Result<Timestamp> {
    let s = s.trim();
    if s == "now" {
        return Ok(now);
    }
    if let Ok(d) = parse_duration(s.trim_start_matches('-')) {
        return Ok(now.checked_sub(d)?);
    }
    if let Ok(ts) = Timestamp::from_str(s) {
        return Ok(ts);
    }
    let normalized = s.replace(' ', "T");
    if let Ok(dt) = civil::DateTime::from_str(&normalized) {
        return Ok(TimeZone::UTC.to_timestamp(dt)?);
    }
    if let Ok(date) = civil::Date::from_str(s) {
        return Ok(TimeZone::UTC.to_timestamp(date.to_datetime(civil::Time::midnight()))?);
    }
    bail!("bad time {s:?}: use e.g. 2h, 7d, 2026-12-08, 2026-12-08T21:04, or an RFC 3339 timestamp (UTC unless an offset is given)")
}

/// `1800` -> `30m`, `5400` -> `1h30m`.
pub fn format_secs(secs: i64) -> String {
    if secs == 0 {
        return "0s".into();
    }
    let mut out = String::new();
    let mut rest = secs;
    for (unit, n) in [("d", 86400), ("h", 3600), ("m", 60), ("s", 1)] {
        if rest >= n {
            out.push_str(&format!("{}{unit}", rest / n));
            rest %= n;
        }
    }
    out
}

/// `2026-12-11T20:03:28Z` style, second precision.
pub fn short(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30m").unwrap().as_secs(), 1800);
        assert_eq!(parse_duration("1h30m").unwrap().as_secs(), 5400);
        assert_eq!(parse_duration("7d").unwrap().as_secs(), 604800);
        assert!(parse_duration("7").is_err());
        assert!(parse_duration("7x").is_err());
        assert_eq!(format_secs(5400), "1h30m");
        assert_eq!(format_secs(300), "5m");
    }

    #[test]
    fn whens() {
        let now: Timestamp = "2026-12-11T20:00:00Z".parse().unwrap();
        assert_eq!(short(parse_when("2h", now).unwrap()), "2026-12-11T18:00:00Z");
        assert_eq!(short(parse_when("2026-12-08", now).unwrap()), "2026-12-08T00:00:00Z");
        assert_eq!(short(parse_when("2026-12-08T21:04", now).unwrap()), "2026-12-08T21:04:00Z");
        assert_eq!(short(parse_when("2026-12-08 21:04:30", now).unwrap()), "2026-12-08T21:04:30Z");
        assert_eq!(short(parse_when("2026-12-08T21:04:30-05:00", now).unwrap()), "2026-12-09T02:04:30Z");
    }
}
