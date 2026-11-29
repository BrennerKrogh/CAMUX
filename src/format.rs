//! Human-readable numbers and dates.

use std::time::{SystemTime, UNIX_EPOCH};

/// Byte count in binary units, labelled the way macOS labels memory
/// (1 GB = 1024^3 bytes).
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Transfer rate in decimal units (1 MB/s = 1,000,000 bytes per second).
pub fn rate(bytes_per_sec: f64) -> String {
    const UNITS: [&str; 4] = ["B/s", "KB/s", "MB/s", "GB/s"];
    let mut value = bytes_per_sec.max(0.0);
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// `fraction` is 0.0..=1.0.
pub fn percent(fraction: f32) -> String {
    format!("{:.0}%", fraction * 100.0)
}

/// Local calendar date for a file timestamp, in YY-MM-DD.
pub fn short_date(time: SystemTime) -> Option<String> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).ok()?,
        Err(error) => {
            -i64::try_from(error.duration().as_secs()).ok()?
                - i64::from(error.duration().subsec_nanos() != 0)
        }
    };
    let tm = local_calendar(seconds);
    (tm.tm_mday > 0).then(|| {
        format!(
            "{:02}-{:02}-{:02}",
            (tm.tm_year + 1900).rem_euclid(100),
            tm.tm_mon + 1,
            tm.tm_mday,
        )
    })
}

/// `Thursday 26 Nov 2026  3:42 pm`, in local time. `at` is seconds since 1970.
pub fn date_time(at: i64) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let tm = local_calendar(at);
    let (hour, half) = twelve_hour(tm.tm_hour.clamp(0, 23) as usize);
    format!(
        "{} {} {} {}  {hour}:{:02} {half}",
        DAYS[tm.tm_wday.rem_euclid(7) as usize],
        tm.tm_mday,
        MONTHS[tm.tm_mon.rem_euclid(12) as usize],
        tm.tm_year + 1900,
        tm.tm_min,
    )
}

/// An hour of the day, 0 to 23, on a twelve-hour clock.
pub fn twelve_hour(hour: usize) -> (usize, &'static str) {
    let half = if hour < 12 { "am" } else { "pm" };
    let hour = match hour % 12 {
        0 => 12,
        hour => hour,
    };
    (hour, half)
}

pub fn local_calendar(at: i64) -> libc::tm {
    let time = at as libc::time_t;
    // SAFETY: Both arguments point to initialized, valid stack values, and
    // localtime_r writes only to the supplied result structure.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_uses_binary_units() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KB");
        assert_eq!(bytes(24 * 1024 * 1024 * 1024), "24.0 GB");
        assert_eq!(bytes(300 * 1024 * 1024), "300 MB");
    }

    #[test]
    fn rate_uses_decimal_units() {
        assert_eq!(rate(0.0), "0 B/s");
        assert_eq!(rate(999.0), "999 B/s");
        assert_eq!(rate(1_500.0), "1.5 KB/s");
        assert_eq!(rate(2_000_000.0), "2.0 MB/s");
        assert_eq!(rate(250_000_000.0), "250 MB/s");
    }

    #[test]
    fn percent_rounds() {
        assert_eq!(percent(0.234), "23%");
        assert_eq!(percent(1.0), "100%");
    }
}
