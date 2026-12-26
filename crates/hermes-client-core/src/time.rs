//! Local time for message timestamps without a date/time crate (shared by the GUI and TUI): the
//! UTC offset is read once at startup (`date +%z` on unix, `GetTimeZoneInformation` on Windows),
//! and `[buffer] timestamp_format` / `date_format` support `%H %I %M %S %p %d %e %m %B %b %A %a
//! %Y %y %%`.

/// The local UTC offset in seconds (0 if it cannot be determined).
pub fn local_offset_secs() -> i64 {
    platform_offset().unwrap_or(0)
}

#[cfg(unix)]
fn platform_offset() -> Option<i64> {
    let out = std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()?;
    parse_offset(String::from_utf8_lossy(&out.stdout).trim())
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn platform_offset() -> Option<i64> {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut info = TIME_ZONE_INFORMATION::default();
    // SAFETY: `info` is a valid, writable TIME_ZONE_INFORMATION for the call's duration.
    let id = unsafe { GetTimeZoneInformation(&mut info) };
    if id == u32::MAX {
        return None;
    }
    // 2 = TIME_ZONE_ID_DAYLIGHT. Bias: UTC = local + bias (minutes).
    let extra = if id == 2 {
        info.DaylightBias
    } else {
        info.StandardBias
    };
    Some(-i64::from(info.Bias + extra) * 60)
}

#[cfg(not(any(unix, windows)))]
fn platform_offset() -> Option<i64> {
    None
}

/// Parses `+0200` / `-0530` (the output of `date +%z`).
#[cfg_attr(not(unix), allow(dead_code))]
pub fn parse_offset(s: &str) -> Option<i64> {
    let (sign, digits) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = digits[..2].parse().ok()?;
    let minutes: i64 = digits[2..].parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

/// `(year, month, day)` from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Local calendar day of a Unix-ms timestamp, for day separators.
/// Days since 1970-01-01 of a calendar date (the inverse of `civil`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The local start of a `YYYY-MM-DD` day, and of the day after it, in Unix ms.
pub fn parse_day(text: &str, offset_secs: i64) -> Option<(i64, i64)> {
    let mut parts = text.trim().split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, m, d);
    if civil(days) != (y, m, d) {
        return None;
    }
    let start = (days * 86_400 - offset_secs) * 1000;
    Some((start, start + 86_400_000))
}

/// The calendar page of a month: its name and year, how many days of the week come before its
/// first one (from Monday), and how many days it has.
pub fn month_page(year: i64, month: u32) -> (String, u32, u32) {
    let month = month.clamp(1, 12);
    let first = days_from_civil(year, month, 1);
    let (next_year, next) = shift_month(year, month, 1);
    let days = days_from_civil(next_year, next, 1) - first;
    // 1970-01-01 was a Thursday.
    let before = (first + 3).rem_euclid(7);
    let title = format!("{} {year}", MONTHS[month as usize - 1]);
    (title, before as u32, days as u32)
}

/// The month `by` months later, or earlier.
pub fn shift_month(year: i64, month: u32, by: i64) -> (i64, u32) {
    let months = year * 12 + i64::from(month) - 1 + by;
    (months.div_euclid(12), months.rem_euclid(12) as u32 + 1)
}

/// The year and month of a moment.
pub fn month_of(unix_ms: i64, offset_secs: i64) -> (i64, u32) {
    let (year, month, _) = civil(day(unix_ms, offset_secs));
    (year, month)
}

pub fn day(unix_ms: i64, offset_secs: i64) -> i64 {
    (unix_ms.div_euclid(1000) + offset_secs).div_euclid(86_400)
}

/// Every code [`format`] knows, with what it stands for; the settings' "Codes" popup lists
/// these, so the two cannot disagree.
pub const CODES: [(&str, &str); 15] = [
    ("%H", "Hour, 00-23"),
    ("%I", "Hour, 01-12"),
    ("%p", "AM or PM"),
    ("%M", "Minute"),
    ("%S", "Second"),
    ("%e", "Day of the month"),
    ("%d", "Day of the month, 2 digits"),
    ("%m", "Month number, 2 digits"),
    ("%B", "Month name"),
    ("%b", "Short month name"),
    ("%A", "Weekday"),
    ("%a", "Short weekday"),
    ("%Y", "Year"),
    ("%y", "Year, 2 digits"),
    ("%%", "A % sign"),
];

pub fn format(unix_ms: i64, pattern: &str, offset_secs: i64) -> String {
    let secs = unix_ms.div_euclid(1000) + offset_secs;
    let (y, mo, d) = civil(secs.div_euclid(86_400));
    let in_day = secs.rem_euclid(86_400);
    let (h, mi, s) = (in_day / 3600, in_day % 3600 / 60, in_day % 60);
    let days = secs.div_euclid(86_400);
    // Called for every timestamp drawn: write into one buffer instead of a string per field.
    use std::fmt::Write as _;
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        // Writing into a `String` cannot fail.
        let _ = match chars.next() {
            Some('H') => write!(out, "{h:02}"),
            Some('I') => write!(out, "{:02}", (h + 11) % 12 + 1),
            Some('p') => out.write_str(if h < 12 { "AM" } else { "PM" }),
            Some('e') => write!(out, "{d}"),
            Some('B') => out.write_str(MONTHS[(mo as usize).clamp(1, 12) - 1]),
            Some('b') => out.write_str(&MONTHS[(mo as usize).clamp(1, 12) - 1][..3]),
            // 1970-01-01 was a Thursday.
            Some('A') => out.write_str(WEEKDAYS[(days + 4).rem_euclid(7) as usize]),
            Some('a') => out.write_str(&WEEKDAYS[(days + 4).rem_euclid(7) as usize][..3]),
            Some('M') => write!(out, "{mi:02}"),
            Some('S') => write!(out, "{s:02}"),
            Some('d') => write!(out, "{d:02}"),
            Some('m') => write!(out, "{mo:02}"),
            Some('Y') => write!(out, "{y}"),
            Some('y') => write!(out, "{:02}", y.rem_euclid(100)),
            Some('%') => out.write_char('%'),
            Some(other) => write!(out, "%{other}"),
            None => out.write_char('%'),
        };
    }
    out
}

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// The whole date and time, spelled out: `Saturday, 31 October 2026 at 13:57:05`.
pub fn long(unix_ms: i64, offset_secs: i64) -> String {
    let secs = unix_ms.div_euclid(1000) + offset_secs;
    let days = secs.div_euclid(86_400);
    let (y, mo, d) = civil(days);
    // 1970-01-01 was a Thursday.
    let weekday = WEEKDAYS[(days + 4).rem_euclid(7) as usize];
    let month = MONTHS[(mo as usize).clamp(1, 12) - 1];
    format!(
        "{weekday}, {d} {month} {y} at {}",
        format(unix_ms, "%H:%M:%S", offset_secs)
    )
}

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// A date like `Mar 4, 2026`.
pub fn short_date(unix_ms: i64, offset_secs: i64) -> String {
    format(unix_ms, "%b %e, %Y", offset_secs)
}

/// How long ago `at` was: "Just now", "5 minutes ago", "3 hours ago", "2 days ago"; past a
/// week, the date.
pub fn ago(now: i64, at: i64, offset_secs: i64) -> String {
    let ago = (now - at).max(0);
    let count = |n: i64, unit: &str| {
        let plural = if n == 1 { "" } else { "s" };
        format!("{n} {unit}{plural} ago")
    };
    match ago {
        _ if ago < MINUTE_MS => "Just now".to_owned(),
        _ if ago < HOUR_MS => count(ago / MINUTE_MS, "minute"),
        _ if ago < DAY_MS => count(ago / HOUR_MS, "hour"),
        _ if ago < 7 * DAY_MS => count(ago / DAY_MS, "day"),
        _ => short_date(at, offset_secs),
    }
}

/// When a device was last used, by the calendar: "Active now" (under 5 minutes),
/// "12 minutes ago", "Today at 14:02", "Yesterday at 14:02", "Tuesday at 09:15" within a week,
/// then the date. `clock` is the time pattern, e.g. `%H:%M`.
pub fn last_active(now: i64, at: i64, offset_secs: i64, clock: &str) -> String {
    let ago = (now - at).max(0);
    if ago < 5 * MINUTE_MS {
        return "Active now".to_owned();
    }
    if ago < HOUR_MS {
        return format!("{} minutes ago", ago / MINUTE_MS);
    }
    let time = format(at, clock, offset_secs);
    match day(now, offset_secs) - day(at, offset_secs) {
        0 => format!("Today at {time}"),
        1 => format!("Yesterday at {time}"),
        2..=6 => format!("{} at {time}", format(at, "%A", offset_secs)),
        _ => short_date(at, offset_secs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ago_reads_as_time_ago_then_a_date() {
        let now = 100 * DAY_MS;
        let ago_ = |ms| ago(now, now - ms, 0);
        assert_eq!(ago_(30_000), "Just now");
        assert_eq!(ago_(MINUTE_MS), "1 minute ago");
        assert_eq!(ago_(59 * MINUTE_MS), "59 minutes ago");
        assert_eq!(ago_(2 * HOUR_MS), "2 hours ago");
        assert_eq!(ago_(3 * DAY_MS), "3 days ago");
        assert_eq!(ago_(8 * DAY_MS), "Apr 3, 1970");
        assert_eq!(ago(now, now + 5, 0), "Just now");
        // 2026-03-04 12:00 UTC.
        assert_eq!(short_date(1_772_625_600_000, 0), "Mar 4, 2026");
    }

    #[test]
    fn last_active_reads_by_the_calendar() {
        // Wednesday 2026-03-04 12:00 UTC.
        let now = 1_772_625_600_000;
        let at = |ms| last_active(now, now - ms, 0, "%H:%M");
        assert_eq!(at(2 * MINUTE_MS), "Active now");
        assert_eq!(at(12 * MINUTE_MS), "12 minutes ago");
        assert_eq!(at(3 * HOUR_MS), "Today at 09:00");
        assert_eq!(
            at(DAY_MS - 2 * HOUR_MS - 2 * MINUTE_MS),
            "Yesterday at 14:02"
        );
        assert_eq!(
            at(2 * DAY_MS + 2 * HOUR_MS + 45 * MINUTE_MS),
            "Monday at 09:15"
        );
        assert_eq!(at(10 * DAY_MS), "Feb 22, 2026");
    }
    #[test]
    fn every_listed_code_is_known() {
        for (code, _) in super::CODES {
            let out = super::format(1_700_000_000_000, code, 0);
            assert!(!out.is_empty(), "{code}");
            if code != "%%" {
                assert!(!out.contains('%'), "{code} gave {out}");
            }
        }
    }

    #[test]
    fn days_parse() {
        let (start, end) = parse_day("2026-10-31", 0).unwrap();
        assert_eq!(format(start, "%Y-%m-%d %H:%M", 0), "2026-10-31 00:00");
        assert_eq!(end - start, 86_400_000);
        let (start, _) = parse_day("2026-10-31", 2 * 3600).unwrap();
        assert_eq!(
            format(start, "%Y-%m-%d %H:%M", 2 * 3600),
            "2026-10-31 00:00"
        );
        assert_eq!(parse_day("2026-02-30", 0), None);
        assert_eq!(parse_day("yesterday", 0), None);
    }

    #[test]
    fn date_and_twelve_hour_tokens() {
        // 2026-10-31 13:57:05 UTC, a Saturday.
        let ms = 1_793_455_025_000;
        assert_eq!(format(ms, "%I:%M %p", 0), "01:57 PM");
        assert_eq!(format(ms - 13 * 3_600_000, "%I:%M %p", 0), "12:57 AM");
        assert_eq!(format(ms - 1_800_000, "%I %p", 0), "01 PM");
        assert_eq!(format(ms, "%A, %e %B %Y", 0), "Saturday, 31 October 2026");
        assert_eq!(format(ms, "%a %e %b", 3600 * 11), "Sun 1 Nov");
        assert_eq!(format(ms, "%B %e, %Y", 0), "October 31, 2026");
        assert_eq!(format(ms, "%d.%m.%Y", 0), "31.10.2026");
    }

    #[test]
    fn long_dates() {
        // 2026-10-31 13:57:05 UTC, a Saturday.
        let ms = 1_793_455_025_000;
        assert_eq!(long(ms, 0), "Saturday, 31 October 2026 at 13:57:05");
        assert_eq!(long(ms, 11 * 3600), "Sunday, 1 November 2026 at 00:57:05");
        assert_eq!(long(0, 0), "Thursday, 1 January 1970 at 00:00:00");
    }

    #[test]
    fn formats() {
        // 2026-10-31 13:57:05 UTC
        let ms = 1_793_455_025_000;
        assert_eq!(format(ms, "%Y-%m-%d %H:%M:%S", 0), "2026-10-31 13:57:05");
        assert_eq!(format(ms, "%H:%M", 2 * 3600), "15:57");
        assert_eq!(format(ms, "%d.%m.%y %%", -14 * 3600), "30.10.26 %");
        assert_eq!(format(0, "%Y-%m-%d", 0), "1970-01-01");
        assert_eq!(day(ms, 0) + 1, day(ms + 11 * 3600 * 1000, 0));
        assert_eq!(
            format(0, "%q 100%", 0),
            "%q 100%",
            "unknown and trailing % stay"
        );
        // The same day as `format` shows, also just before 1970.
        assert_eq!(format(-1, "%Y-%m-%d", 0), "1969-12-31");
        assert_eq!(day(-1, 0), -1);
    }

    #[test]
    fn offsets() {
        assert_eq!(parse_offset("+0200"), Some(7200));
        assert_eq!(parse_offset("-0530"), Some(-19800));
        assert_eq!(parse_offset("0200"), None);
        assert_eq!(parse_offset("+2"), None);
    }

    #[test]
    fn a_calendar_page_starts_on_the_right_day() {
        assert_eq!(month_page(2026, 12), ("December 2026".into(), 1, 31));
        assert_eq!(month_page(2024, 2), ("February 2024".into(), 3, 29));
        assert_eq!(month_page(1970, 1), ("January 1970".into(), 3, 31));
        assert_eq!(shift_month(2026, 12, 1), (2027, 1));
        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(month_of(0, -3600), (1969, 12));
    }
}
