//! Local time for the drawer, the CLI and `lineside ls --since`.

/// Local calendar fields of a moment, from the C library's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 is Sunday.
    pub weekday: u32,
    /// Days since 1 January, from 0: with `year`, names the day.
    pub yday: u32,
    /// Seconds east of UTC.
    pub offset: i64,
}

pub fn local(ms: u64) -> Local {
    let t = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r writes into the tm we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    Local {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
        weekday: tm.tm_wday as u32,
        yday: tm.tm_yday as u32,
        offset: tm.tm_gmtoff,
    }
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// How long ago, for a row: `now`, `4m`, `2h` within the day, then the day
/// and time (`Tue 22:41`) within a week, then the date (`3 Dec`).
pub fn ago(now: u64, then: u64) -> String {
    let secs = now.saturating_sub(then) / 1000;
    if secs < 60 {
        return "now".into();
    }
    if secs < 3600 {
        return format!("{}m", secs / 60);
    }
    let (n, t) = (local(now), local(then));
    let same_day = n.year == t.year && n.yday == t.yday;
    if same_day {
        return format!("{}h", secs / 3600);
    }
    if secs < 6 * 86400 {
        return format!("{} {:02}:{:02}", DAYS[t.weekday as usize], t.hour, t.minute);
    }
    format!("{} {}", t.day, MONTHS[(t.month - 1) as usize])
}

/// `Today 08:14`, `Yesterday 22:41`, `Tue 15:03` or `3 Dec 15:03`, for the
/// CLI's list.
pub fn stamp(now: u64, then: u64) -> String {
    let (n, t) = (local(now), local(then));
    let clock = format!("{:02}:{:02}", t.hour, t.minute);
    let days = day_number(&n) - day_number(&t);
    match days {
        0 => format!("Today {clock}"),
        1 => format!("Yesterday {clock}"),
        2..=6 => format!("{} {clock}", DAYS[t.weekday as usize]),
        _ => format!("{} {} {clock}", t.day, MONTHS[(t.month - 1) as usize]),
    }
}

/// Days since the epoch in local time, to count calendar days between two
/// moments.
fn day_number(l: &Local) -> i64 {
    // Days from civil (Howard Hinnant's algorithm).
    let (y, m, d) = (l.year as i64, l.month as i64, l.day as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Midnight that starts the local day holding `ms`.
pub fn start_of_day(ms: u64) -> u64 {
    let l = local(ms);
    let into = (l.hour as u64 * 3600 + l.minute as u64 * 60 + l.second as u64) * 1000 + ms % 1000;
    ms.saturating_sub(into)
}

/// The next local midnight after `ms`. A day is not always 24 hours (a
/// clock change), so this walks forward from 23 hours later.
pub fn next_midnight(ms: u64) -> u64 {
    let today = start_of_day(ms);
    let mut t = today + 23 * 3_600_000;
    while start_of_day(t) == today {
        t += 600_000;
    }
    start_of_day(t)
}

/// `HH:MM` in local time.
pub fn clock(ms: u64) -> String {
    let l = local(ms);
    format!("{:02}:{:02}", l.hour, l.minute)
}

/// RFC 3339 in local time with its offset: `2026-12-17T10:32:05-06:00`.
pub fn rfc3339(ms: u64) -> String {
    let l = local(ms);
    let sign = if l.offset < 0 { '-' } else { '+' };
    let off = l.offset.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        l.year,
        l.month,
        l.day,
        l.hour,
        l.minute,
        l.second,
        off / 3600,
        (off % 3600) / 60
    )
}

/// A span such as `45s`, `30m`, `2h`, `1d` or `2w`, in milliseconds.
pub fn parse_span(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit())?;
    let (n, unit) = s.split_at(split);
    let n: u64 = n.parse().ok()?;
    let secs = match unit {
        "s" | "sec" | "secs" => 1,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86400,
        "w" | "week" | "weeks" => 7 * 86400,
        _ => return None,
    };
    n.checked_mul(secs * 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans() {
        assert_eq!(parse_span("2h"), Some(7_200_000));
        assert_eq!(parse_span("30m"), Some(1_800_000));
        assert_eq!(parse_span("1d"), Some(86_400_000));
        assert_eq!(parse_span("2w"), Some(1_209_600_000));
        assert_eq!(parse_span("45s"), Some(45_000));
        assert_eq!(parse_span("h"), None);
        assert_eq!(parse_span("2"), None);
        assert_eq!(parse_span("2y"), None);
    }

    #[test]
    fn ages() {
        let now = 1_797_500_000_000;
        assert_eq!(ago(now, now - 10_000), "now");
        assert_eq!(ago(now, now - 4 * 60_000), "4m");
        assert!(ago(now, now - 9 * 86_400_000).contains(' '));
    }

    #[test]
    fn days_count_in_local_time() {
        let a = Local {
            year: 2026,
            month: 3,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            weekday: 0,
            yday: 59,
            offset: 0,
        };
        let b = Local {
            month: 2,
            day: 28,
            ..a
        };
        assert_eq!(day_number(&a) - day_number(&b), 1);
        let epoch = Local {
            year: 1970,
            month: 1,
            day: 1,
            ..a
        };
        assert_eq!(day_number(&epoch), 0);
    }

    #[test]
    fn days_start_at_midnight() {
        let now = 1_797_500_000_123;
        let s = start_of_day(now);
        let l = local(s);
        assert_eq!((l.hour, l.minute, l.second), (0, 0, 0));
        assert!(s <= now && now - s < 86_400_000);
        let n = next_midnight(now);
        assert!(n > now && n - s >= 23 * 3_600_000 && n - s <= 25 * 3_600_000);
        assert_eq!(start_of_day(n), n);
    }

    #[test]
    fn rfc3339_has_an_offset() {
        let s = rfc3339(1_797_500_000_000);
        assert_eq!(s.len(), 25, "{s}");
        assert!(s.contains('T'));
    }
}
