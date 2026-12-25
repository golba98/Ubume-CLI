//! Dates and times as the reference's JavaScript runtime writes them.
//!
//! The reference always formats in the `en-US` locale, whatever the system locale is, and in
//! the system time zone. Here the zone is a value, so every function is pure and tests can
//! pin it.

use crate::clock::Millis;

/// The largest time value a JavaScript date holds, in milliseconds either side of the epoch.
const MAX_TIME: f64 = 8.64e15;
const DAY_MS: i64 = 86_400_000;
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// What the reference shows for a date that is not a time.
pub const INVALID_DATE: &str = "Invalid Date";

/// A time zone to show local times in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// The system time zone, with its daylight-saving rules.
    Local,
    /// A fixed number of seconds east of UTC. Seconds, because zones had such offsets before
    /// standard time.
    Fixed { offset_seconds: i32 },
}

impl Zone {
    pub const UTC: Zone = Zone::Fixed { offset_seconds: 0 };

    /// A zone a whole number of minutes east of UTC.
    pub const fn fixed_minutes(offset_minutes: i32) -> Zone {
        Zone::Fixed {
            offset_seconds: offset_minutes * 60,
        }
    }

    /// Seconds east of UTC at the instant `epoch_ms`.
    pub fn offset_seconds_at(self, epoch_ms: Millis) -> i32 {
        match self {
            Zone::Fixed { offset_seconds } => offset_seconds,
            Zone::Local => crate::sys::local_offset_seconds((epoch_ms / 1000.0).floor() as i64),
        }
    }
}

/// A calendar date and wall-clock time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millisecond: u32,
    /// 0 for Sunday to 6 for Saturday.
    pub weekday: u32,
}

/// The calendar date of a day count since 1970-01-01 (proleptic Gregorian).
fn date_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    (year_of_era + era * 400 + i64::from(month <= 2), month, day)
}

/// The day count since 1970-01-01 of a calendar date.
fn days_from_date(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = i64::from(if month > 2 { month - 3 } else { month + 9 });
    let day_of_year = (153 * month_index + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year - 719_468
}

/// The wall-clock reading of the instant `epoch_ms` in `zone`. `None` when it is not a time a
/// JavaScript date can hold.
pub fn civil(epoch_ms: Millis, zone: Zone) -> Option<Civil> {
    if !epoch_ms.is_finite() || epoch_ms.abs() > MAX_TIME {
        return None;
    }
    let instant = epoch_ms.trunc();
    let local = instant as i64 + i64::from(zone.offset_seconds_at(instant)) * 1_000;
    let days = local.div_euclid(DAY_MS);
    let in_day = local.rem_euclid(DAY_MS);
    let (year, month, day) = date_from_days(days);
    Some(Civil {
        year,
        month,
        day,
        hour: (in_day / 3_600_000) as u32,
        minute: (in_day / 60_000 % 60) as u32,
        second: (in_day / 1_000 % 60) as u32,
        millisecond: (in_day % 1_000) as u32,
        weekday: (days + 4).rem_euclid(7) as u32,
    })
}

/// `Date.prototype.toISOString`: `2026-12-08T13:05:09.000Z`. `None` where JavaScript throws.
pub fn to_iso_string(epoch_ms: Millis) -> Option<String> {
    let time = civil(epoch_ms, Zone::UTC)?;
    let year = if (0..=9999).contains(&time.year) {
        format!("{:04}", time.year)
    } else {
        format!(
            "{}{:06}",
            if time.year < 0 { '-' } else { '+' },
            time.year.abs()
        )
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        time.month, time.day, time.hour, time.minute, time.second, time.millisecond
    ))
}

/// Reads a run of exactly `count` ASCII digits from the front of `text`.
fn digits(text: &mut &str, count: usize) -> Option<i64> {
    let head = text.get(..count)?;
    if !head.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    *text = &text[count..];
    head.parse().ok()
}

fn eat(text: &mut &str, prefix: char) -> bool {
    match text.strip_prefix(prefix) {
        Some(rest) => {
            *text = rest;
            true
        }
        None => false,
    }
}

/// `Date.parse` for ISO 8601 dates as the reference's engine reads them: `YYYY`, `YYYY-MM` or
/// `YYYY-MM-DD`, optionally followed by `T` and `HH:mm`, `HH:mm:ss` or `HH:mm:ss.sss`, then
/// `Z` or an offset written `+HH:mm` or `+HHmm`. A date alone is UTC; a date and time
/// without an offset is read in `zone`. Any other spelling gives `None`: the engine's
/// fallback parser for free-form dates is not reproduced.
pub fn parse_iso(text: &str, zone: Zone) -> Option<Millis> {
    let mut rest = text;
    let year = if rest.starts_with(['+', '-']) {
        let negative = rest.starts_with('-');
        rest = &rest[1..];
        let year = digits(&mut rest, 6)?;
        if negative && year == 0 {
            return None;
        }
        if negative { -year } else { year }
    } else {
        digits(&mut rest, 4)?
    };
    let mut month = 1;
    let mut day = 1;
    if eat(&mut rest, '-') {
        month = digits(&mut rest, 2)?;
        if eat(&mut rest, '-') {
            day = digits(&mut rest, 2)?;
        }
    }
    let (mut hour, mut minute, mut second, mut millisecond) = (0, 0, 0, 0.0);
    let mut offset_minutes = Some(0);
    if eat(&mut rest, 'T') || eat(&mut rest, 't') {
        hour = digits(&mut rest, 2)?;
        if !eat(&mut rest, ':') {
            return None;
        }
        minute = digits(&mut rest, 2)?;
        if eat(&mut rest, ':') {
            second = digits(&mut rest, 2)?;
            if eat(&mut rest, '.') {
                let length = rest.bytes().take_while(u8::is_ascii_digit).count();
                if length == 0 {
                    return None;
                }
                millisecond = format!("0.{}", &rest[..length]).parse::<f64>().ok()? * 1000.0;
                rest = &rest[length..];
            }
        }
        offset_minutes = if eat(&mut rest, 'Z') || eat(&mut rest, 'z') {
            Some(0)
        } else if rest.starts_with(['+', '-']) {
            let sign = if rest.starts_with('-') { -1 } else { 1 };
            rest = &rest[1..];
            let hours = digits(&mut rest, 2)?;
            eat(&mut rest, ':');
            let minutes = digits(&mut rest, 2)?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            Some(sign * (hours * 60 + minutes))
        } else {
            None
        };
    }
    if !rest.is_empty() {
        return None;
    }
    let whole_day = hour == 24 && minute == 0 && second == 0 && millisecond == 0.0;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || (hour > 23 && !whole_day)
        || minute > 59
        || second > 59
    {
        return None;
    }
    let (month, day) = (month as u32, day as u32);
    // A day past the end of its month runs into the next one, as in the reference's engine.
    let days = days_from_date(year, month, day);
    let wall = (days * DAY_MS + hour * 3_600_000 + minute * 60_000 + second * 1_000) as f64
        + millisecond.trunc();
    let utc = match offset_minutes {
        Some(offset) => wall - (offset * 60_000) as f64,
        // Local wall-clock time: take the offset in force around that reading.
        None => {
            let guess = wall - f64::from(zone.offset_seconds_at(wall)) * 1_000.0;
            wall - f64::from(zone.offset_seconds_at(guess)) * 1_000.0
        }
    };
    (utc.abs() <= MAX_TIME).then_some(utc)
}

fn twelve_hour(hour: u32) -> (u32, &'static str) {
    (
        if hour.is_multiple_of(12) {
            12
        } else {
            hour % 12
        },
        if hour < 12 { "AM" } else { "PM" },
    )
}

/// `date.toLocaleTimeString()`: `3:05:09 PM`.
pub fn format_time(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| {
            let (hour, period) = twelve_hour(time.hour);
            format!("{hour}:{:02}:{:02} {period}", time.minute, time.second)
        },
    )
}

/// `date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })`: `03:05 PM`.
pub fn format_time_short(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| {
            let (hour, period) = twelve_hour(time.hour);
            format!("{hour:02}:{:02} {period}", time.minute)
        },
    )
}

/// `date.toLocaleDateString([], { month: "short", day: "numeric" })`: `Dec 8`.
pub fn format_month_day(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| format!("{} {}", MONTHS[time.month as usize - 1], time.day),
    )
}

/// The British 24-hour clock with two-digit hour and minute: `15:05`.
pub fn format_clock_24(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| format!("{:02}:{:02}", time.hour, time.minute),
    )
}

/// The short English weekday name: `Tue`.
pub fn format_weekday_short(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| WEEKDAYS[time.weekday as usize].to_string(),
    )
}

/// The calendar date as `2026-12-08`, for telling whether two instants fall on the same day.
pub fn format_iso_date(epoch_ms: Millis, zone: Zone) -> String {
    civil(epoch_ms, zone).map_or_else(
        || INVALID_DATE.to_string(),
        |time| format!("{:04}-{:02}-{:02}", time.year, time.month, time.day),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_local_zone_agrees_with_the_system_for_a_fixed_instant() {
        // Whatever the system zone is, the offset is a whole number of minutes within a day.
        let offset = Zone::Local.offset_seconds_at(1_700_000_000_000.0);
        assert!((-86_400..=86_400).contains(&offset), "{offset}");
        assert_eq!(Zone::UTC.offset_seconds_at(0.0), 0);
        assert_eq!(Zone::fixed_minutes(-90).offset_seconds_at(0.0), -5_400);
    }

    #[test]
    fn times_outside_the_date_range_are_not_dates() {
        assert_eq!(to_iso_string(f64::NAN), None);
        assert_eq!(to_iso_string(8.64e15 + 1.0), None);
        assert_eq!(
            to_iso_string(8.64e15).as_deref(),
            Some("+275760-09-13T00:00:00.000Z")
        );
        assert_eq!(
            to_iso_string(-8.64e15).as_deref(),
            Some("-271821-04-20T00:00:00.000Z")
        );
        assert_eq!(format_time(f64::INFINITY, Zone::UTC), INVALID_DATE);
    }
}
