//! Reset-time rendering and parsing, cross-platform via the `time` crate.
//!
//! Providers report resets either as Unix seconds or as ISO 8601 strings.
//! The pretty output shows local time; when the local zone cannot be
//! determined, UTC is shown rather than hiding a reset we could not place.

use crate::usage::Reset;
use time::{
    OffsetDateTime, PrimitiveDateTime, UtcOffset, format_description::BorrowedFormatItem,
    macros::format_description,
};

/// Local wall-clock display: ISO-like and unambiguous, unlike a
/// locale-specific ordering.
const DISPLAY: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
/// The naive shapes providers emit without a zone: `T` or space separated,
/// seconds optional, down to a bare date.
const DATE_TIME: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]");
const DATE_TIME_SPACE: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
const DATE_TIME_NOSEC: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]");
const DATE_TIME_NOSEC_SPACE: &[BorrowedFormatItem<'_>] =
    format_description!("[year]-[month]-[day] [hour]:[minute]");
const DATE_ONLY: &[BorrowedFormatItem<'_>] = format_description!("[year]-[month]-[day]");

pub fn format(reset: &Reset) -> Option<String> {
    let seconds = match reset {
        Reset::UnixSeconds(seconds) => i64::try_from(*seconds).ok()?,
        Reset::Timestamp(value) => unix_string_or_iso(value)?,
    };
    format_at(seconds, local_offset())
}

/// The system's local offset, or UTC when it cannot be determined.
fn local_offset() -> UtcOffset {
    UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC)
}

fn format_at(seconds: i64, offset: UtcOffset) -> Option<String> {
    let moment = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    moment.to_offset(offset).format(DISPLAY).ok()
}

/// Some providers stringify their unix timestamps; recognize those before
/// trying ISO 8601. An all-digit string cannot be an ISO timestamp, so
/// the discrimination is exact.
fn unix_string_or_iso(value: &str) -> Option<i64> {
    let value = value.trim();
    value.parse::<i64>().ok().or_else(|| iso_seconds(value))
}

/// ISO 8601 in the shapes providers actually send: RFC 3339 first (it
/// carries zones and fractional seconds), then naive date-times — treated
/// as UTC, since every provider we query reports UTC — down to a date.
fn iso_seconds(value: &str) -> Option<i64> {
    if let Ok(parsed) = OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
    {
        return Some(parsed.unix_timestamp());
    }
    // A fractional part RFC 3339 did not accept: validate it as digits and
    // parse the whole seconds it truncates.
    let whole = match value.split_once('.') {
        Some((whole, fraction)) => {
            let valid = (1..=9).contains(&fraction.len())
                && fraction.bytes().all(|byte| byte.is_ascii_digit());
            if !valid {
                return None;
            }
            whole
        }
        None => value,
    };
    for format in [
        DATE_TIME,
        DATE_TIME_SPACE,
        DATE_TIME_NOSEC,
        DATE_TIME_NOSEC_SPACE,
    ] {
        if let Ok(parsed) = PrimitiveDateTime::parse(whole, format) {
            return Some(parsed.assume_utc().unix_timestamp());
        }
    }
    // A bare date means midnight UTC.
    let date = time::Date::parse(whole, DATE_ONLY).ok()?;
    let midnight = date.with_hms(0, 0, 0).ok()?;
    Some(midnight.assume_utc().unix_timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOV_2_2026_UTC: i64 = 1_793_577_600;

    #[test]
    fn parses_provider_timestamp_shapes() {
        assert_eq!(
            unix_string_or_iso("2026-11-02T00:00:00Z"),
            Some(NOV_2_2026_UTC)
        );
        assert_eq!(
            unix_string_or_iso("2026-11-02T10:30:00+02:00"),
            Some(NOV_2_2026_UTC + 8 * 3600 + 1800)
        );
        assert_eq!(
            unix_string_or_iso("2026-11-02 00:00:00.123456"),
            Some(NOV_2_2026_UTC)
        );
        assert_eq!(unix_string_or_iso("2026-11-02"), Some(NOV_2_2026_UTC));
        // A stringified unix timestamp is recognized as one.
        assert_eq!(unix_string_or_iso("1793577600"), Some(NOV_2_2026_UTC));
    }

    #[test]
    fn rejects_unparseable_or_invalid_timestamps() {
        for value in [
            "soon",
            "2026-13-01T00:00:00Z",
            "2026-02-30",
            "24:00:00",
            "2026-11-02T00:00:00Q",
            "2026-11-02T00:00:00.",
        ] {
            assert_eq!(iso_seconds(value), None, "{value}");
        }
    }

    #[test]
    fn formats_resets_at_an_explicit_offset() {
        // Formatting is deterministic at a given offset; the local offset's
        // own resolution is the environment's business, not the test's.
        assert_eq!(
            format_at(NOV_2_2026_UTC, UtcOffset::UTC).as_deref(),
            Some("2026-11-02 00:00:00")
        );
        let utc_plus_8 = UtcOffset::from_hms(8, 0, 0).unwrap();
        assert_eq!(
            format_at(NOV_2_2026_UTC, utc_plus_8).as_deref(),
            Some("2026-11-02 08:00:00")
        );
        // Whatever the local zone, a whole-minute offset renders whole
        // seconds as :00.
        assert!(
            format(&Reset::UnixSeconds(NOV_2_2026_UTC as u64))
                .is_some_and(|formatted| formatted.ends_with(":00"))
        );
    }
}
