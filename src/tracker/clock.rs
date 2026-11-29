//! Wall-clock time in whole seconds since 1970, and the local calendar.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::format::{local_calendar as local, twelve_hour};

pub const DAY: i64 = 24 * 60 * 60;

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// Local midnight at the start of the day containing `at`.
pub fn day_start(at: i64) -> i64 {
    let mut tm = local(at);
    tm.tm_hour = 0;
    tm.tm_min = 0;
    tm.tm_sec = 0;
    tm.tm_isdst = -1;
    // SAFETY: `tm` is a valid, initialised structure.
    unsafe { libc::mktime(&mut tm) as i64 }
}

/// The day before or after `day` (a [`day_start`]), by `offset` days.
pub fn shift_day(day: i64, offset: i64) -> i64 {
    // Noon keeps daylight-saving changes from skipping or repeating a day.
    day_start(day + DAY / 2 + offset * DAY)
}

/// `2026-11-26`, used for file names.
pub fn day_key(at: i64) -> String {
    let tm = local(at);
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

/// `Thu 26 Nov`.
pub fn day_title(at: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let tm = local(at);
    format!(
        "{} {} {}",
        DAYS[tm.tm_wday.rem_euclid(7) as usize],
        tm.tm_mday,
        MONTHS[tm.tm_mon.rem_euclid(12) as usize]
    )
}

/// Local hour of the day, 0 to 23.
pub fn hour(at: i64) -> usize {
    local(at).tm_hour.clamp(0, 23) as usize
}

/// `2:05 pm`.
pub fn clock_time(at: i64) -> String {
    let tm = local(at);
    let (hour, half) = twelve_hour(tm.tm_hour.clamp(0, 23) as usize);
    format!("{hour}:{:02} {half}", tm.tm_min)
}

/// An hour of the day, 0 to 23, as `12 am`, `9 am`, `2 pm`.
pub fn hour_label(hour: usize) -> String {
    let (hour, half) = twelve_hour(hour);
    format!("{hour} {half}")
}

/// `3 h 12 m`, `45 m`, `<1 m`.
pub fn duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => "<1 m".to_owned(),
        (0, minutes) => format!("{minutes} m"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} m"),
    }
}

/// Seconds since 1970 for a UTC timestamp like `2026-11-26T22:46:11.649Z`.
pub fn parse_iso(text: &str) -> Option<i64> {
    let number = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    Some(days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60 + second)
}

/// `at` as a UTC timestamp like `2026-11-26T22:46:11Z`.
pub fn iso_utc(at: i64) -> String {
    let days = at.div_euclid(DAY);
    let seconds = at.rem_euclid(DAY);
    // Inverse of `days_from_civil`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

/// Days from 1970-01-01 to the given date in the proleptic Gregorian calendar.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
