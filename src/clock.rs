//! Reset-time rendering.
//!
//! Providers report resets either as Unix seconds or as ISO 8601 strings. The
//! pretty output shows a local time using the C library's `strftime`, so
//! `%x %X` follows the user's locale the same way `date` does.

use crate::usage::Reset;

/// Rust programs start in the "C" locale regardless of the environment.
/// Passing an empty string opts LC_TIME into the environment variables, which
/// is required for `%x`/`%X` to match the rest of the user's tools.
pub fn init_locale() {
    // SAFETY: setlocale is process-global, but this runs before any output and
    // the rest of the program does no locale-sensitive formatting.
    unsafe {
        libc::setlocale(libc::LC_TIME, c"".as_ptr());
    }
}

pub fn format(reset: &Reset) -> Option<String> {
    let seconds = match reset {
        Reset::UnixSeconds(seconds) => i64::try_from(*seconds).ok()?,
        Reset::Timestamp(value) => unix_string_or_timestamp(value)?,
    };
    format_local(seconds)
}

/// Some providers stringify their unix timestamps; recognize those before
/// trying ISO 8601. An all-digit string cannot be an ISO timestamp, so
/// the discrimination is exact.
fn unix_string_or_timestamp(value: &str) -> Option<i64> {
    let value = value.trim();
    value.parse::<i64>().ok().or_else(|| parse_timestamp(value))
}

fn format_local(seconds: i64) -> Option<String> {
    // Reset times are far below the 32-bit time_t upper bound, so this cast is
    // lossless on every platform this CLI supports.
    let time = seconds as libc::time_t;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r fills the whole tm on success, and we only read it
    // after that success.
    let tm = unsafe {
        if libc::localtime_r(&time, tm.as_mut_ptr()).is_null() {
            return None;
        }
        tm.assume_init()
    };
    let mut buffer = [0 as libc::c_char; 128];
    // SAFETY: tm is initialized and buffer points to 128 writable bytes.
    let written =
        unsafe { libc::strftime(buffer.as_mut_ptr(), buffer.len(), c"%x %X".as_ptr(), &tm) };
    if written == 0 {
        return None;
    }
    // SAFETY: strftime wrote `written` bytes into the buffer.
    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), written) };
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

/// Parse the subset of ISO 8601 that provider APIs return: a calendar date
/// with an optional `T`/space-separated time, fractional seconds, and `Z`,
/// `+HH:MM`, or `-HH:MM` zone. Missing zones are treated as UTC because every
/// provider we query reports UTC.
fn parse_timestamp(value: &str) -> Option<i64> {
    let value = value.trim();
    let (date, rest) = match value.split_once(['T', ' ']) {
        Some((date, rest)) => (date, Some(rest)),
        None => (value, None),
    };
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: u32 = date.next()?.parse().ok()?;
    let day: u32 = date.next()?.parse().ok()?;
    if date.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return None;
    }
    let (seconds_of_day, offset) = match rest {
        Some(rest) => {
            let (time, zone) = split_zone(rest);
            (parse_time(time)?, parse_offset(zone)?)
        }
        None => (0, 0),
    };
    Some(days_from_civil(year, month, day) * 86_400 + seconds_of_day - offset)
}

fn split_zone(time: &str) -> (&str, Option<&str>) {
    if let Some(time) = time.strip_suffix(['Z', 'z']) {
        return (time, Some("Z"));
    }
    match time.find(['+', '-']) {
        Some(index) => (&time[..index], Some(&time[index..])),
        None => (time, None),
    }
}

fn parse_time(text: &str) -> Option<i64> {
    let text = text.split_once('.').map_or(text, |(whole, _)| whole);
    let mut parts = text.split(':');
    let hour: u32 = parts.next()?.parse().ok()?;
    let minute: u32 = parts.next()?.parse().ok()?;
    let second: u32 = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))
}

fn parse_offset(zone: Option<&str>) -> Option<i64> {
    let Some(zone) = zone else {
        return Some(0);
    };
    if zone.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &zone[1..];
    let (hours, minutes) = match rest.split_once(':') {
        Some((hours, minutes)) => (hours, minutes),
        None if rest.len() == 4 => rest.split_at(2),
        None if rest.len() == 2 => (rest, ""),
        None => return None,
    };
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = if minutes.is_empty() {
        0
    } else {
        minutes.parse().ok()?
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + minutes * 60))
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since the Unix epoch for a proleptic Gregorian date, using Howard
/// Hinnant's civil-calendar algorithm.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day = i64::from(day);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOV_2_2026_UTC: i64 = 1_793_577_600;

    #[test]
    fn parses_provider_timestamp_shapes() {
        assert_eq!(
            parse_timestamp("2026-11-02T00:00:00Z"),
            Some(NOV_2_2026_UTC)
        );
        assert_eq!(
            parse_timestamp("2026-11-02T10:30:00+02:00"),
            Some(NOV_2_2026_UTC + 8 * 3600 + 1800)
        );
        assert_eq!(
            parse_timestamp("2026-11-02 00:00:00.123456"),
            Some(NOV_2_2026_UTC)
        );
        assert_eq!(parse_timestamp("2026-11-02"), Some(NOV_2_2026_UTC));
    }

    #[test]
    fn rejects_unparseable_or_invalid_timestamps() {
        for value in [
            "soon",
            "2026-13-01T00:00:00Z",
            "2026-02-30",
            "24:00:00",
            "2026-11-02T00:00:00Q",
        ] {
            assert_eq!(parse_timestamp(value), None, "{value}");
        }
    }

    #[test]
    fn formats_resets_in_the_c_locale() {
        // Tests run in the default C locale and no other test calls
        // setlocale, so %x/%X are deterministic once the zone is fixed.
        // SAFETY: this test is the only one that touches TZ and timer state.
        unsafe {
            std::env::set_var("TZ", "UTC");
        }
        assert_eq!(
            format(&Reset::UnixSeconds(NOV_2_2026_UTC as u64)).as_deref(),
            Some("11/02/26 00:00:00")
        );
        // A stringified unix timestamp is recognized as one.
        assert_eq!(
            format(&Reset::Timestamp("1793577600".into())).as_deref(),
            Some("11/02/26 00:00:00")
        );
    }
}
