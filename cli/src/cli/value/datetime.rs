use jiff::civil::{Date as JiffDate, DateTime as JiffDateTime};
use std::{
    borrow::Cow,
    fmt::{self, Display, Formatter},
    str::FromStr,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, thiserror::Error)]
pub enum DateTimeError {
    #[error(transparent)]
    JiffParse(#[from] jiff::Error),
    #[error(transparent)]
    ParseDateTime(#[from] parse_datetime::ParseDateTimeError),
    #[error("Date/time '{0}' is out of range for SystemTime on this platform")]
    OutOfRange(String),
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub enum DateTime {
    Naive(JiffDateTime),
    Zoned(jiff::ZonedDateTime),
    Date(JiffDate),
    Epoch(i64, u32), // Unix epoch timestamp in seconds and subsec nanos
}

impl DateTime {
    /// Returns this instant as `(seconds, subsec_nanoseconds)` such that
    /// the represented instant equals
    /// `UNIX_EPOCH + seconds * 1s + subsec_nanoseconds * 1ns`.
    #[inline]
    fn epoch_components(&self) -> (i64, u32) {
        match self {
            Self::Naive(naive) => resolve_civil(*naive, system_zone()),
            Self::Zoned(zoned) => {
                let ts = zoned.timestamp();
                (ts.as_second(), zoned.subsec_nanosecond() as u32)
            }
            Self::Date(date) => resolve_civil(date.at(0, 0, 0, 0), system_zone()),
            Self::Epoch(seconds, nanos) => (*seconds, *nanos),
        }
    }

    /// Returns `true` if this instant is representable as `SystemTime` on
    /// the current platform.
    #[inline]
    fn is_representable(&self) -> bool {
        let (seconds, nanos) = self.epoch_components();
        epoch_to_system_time(seconds, nanos).is_some()
    }

    /// Converts this `DateTime` to `SystemTime`.
    ///
    /// `FromStr` validates every variant against the platform's `SystemTime`
    /// range, so production values produced by parsing are guaranteed to be
    /// representable. The `expect` here makes that invariant explicit and
    /// surfaces a real bug loudly if the parser is ever bypassed.
    #[inline]
    pub fn to_system_time(&self) -> SystemTime {
        let (seconds, nanos) = self.epoch_components();
        epoch_to_system_time(seconds, nanos)
            .expect("DateTime invariant: FromStr must reject values that overflow SystemTime")
    }
}

/// System time zone, or UTC when it cannot be determined.
#[inline]
fn system_zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC)
}

/// Resolve a zone-less civil datetime in the given zone, saturating
/// out-of-range values to the nearest representable instant.
#[inline]
fn resolve_civil(dt: JiffDateTime, zone: jiff::tz::TimeZone) -> (i64, u32) {
    let timestamp = dt
        .to_zoned_datetime(zone)
        .or_else(|_| dt.to_zoned_datetime(jiff::tz::TimeZone::UTC))
        .map(|zoned| zoned.timestamp())
        .unwrap_or_else(|_| {
            if dt.year() >= 0 {
                jiff::Timestamp::MAX
            } else {
                jiff::Timestamp::MIN
            }
        });
    (timestamp.as_second(), timestamp.subsec_nanosecond() as u32)
}

/// Returns the `SystemTime` equal to
/// `UNIX_EPOCH + seconds * 1s + nanoseconds * 1ns`, or `None` if it is
/// outside the platform's representable range.
#[inline]
fn epoch_to_system_time(seconds: i64, nanoseconds: u32) -> Option<SystemTime> {
    // `unsigned_abs` handles `i64::MIN` without panicking.
    let abs_secs = std::time::Duration::from_secs(seconds.unsigned_abs());
    let subsec = std::time::Duration::from_nanos(nanoseconds as u64);
    let floor = if seconds >= 0 {
        UNIX_EPOCH.checked_add(abs_secs)?
    } else {
        UNIX_EPOCH.checked_sub(abs_secs)?
    };
    floor.checked_add(subsec)
}

impl Display for DateTime {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            // Preserve the historical chrono-style space-separated form so
            // user-visible output (errors, debug rendering) does not flip to
            // the T-separated jiff default during the chrono → jiff migration.
            Self::Naive(naive) => write!(f, "{}", naive.strftime("%Y-%m-%d %H:%M:%S")),
            Self::Zoned(zoned) => Display::fmt(zoned, f),
            Self::Date(date) => Display::fmt(date, f),
            Self::Epoch(seconds, nanos) => {
                if *seconds < 0 && *nanos > 0 {
                    // Reverse the timespec encoding: `(secs<0, nanos>0)`
                    // represents algebraic `-((|secs|-1).(1e9-nanos))`. The
                    // `|secs|-1 == 0` case prints `-0.<frac>` so the sign is
                    // not lost when the magnitude is sub-second.
                    let display_nanos = 1_000_000_000 - nanos;
                    let display_secs_abs = seconds.unsigned_abs() - 1;
                    if display_secs_abs == 0 {
                        write!(f, "@-0.{display_nanos:09}")
                    } else {
                        write!(f, "@-{display_secs_abs}.{display_nanos:09}")
                    }
                } else {
                    write!(f, "@{seconds}.{nanos:09}")
                }
            }
        }
    }
}

/// Detect whether a string carries a time-zone marker (`Z`, `+HH:MM`,
/// `-HH:MM`, or jiff's `[Region/City]` suffix). jiff's
/// [`civil::DateTime::from_str`] silently drops such suffixes — letting a
/// TZ-aware string fall through to the [`Naive`](DateTime::Naive) branch and
/// silently lose the offset. This filter routes those inputs to the [`Zoned`]
/// branch instead.
#[inline]
fn has_timezone_marker(s: &str) -> bool {
    let bytes = s.as_bytes();
    if s.ends_with('Z') || memchr::memchr(b'[', bytes).is_some() {
        return true;
    }
    let Some(t_pos) = memchr::memchr(b'T', bytes) else {
        return false;
    };
    // Within the time portion, only digits, `:`, and `.` are valid; any `+`
    // or `-` therefore signals a UTC offset.
    memchr::memchr2(b'+', b'-', &bytes[t_pos + 1..]).is_some()
}

#[inline]
fn parse_zoned(s: &str) -> Result<jiff::ZonedDateTime, DateTimeError> {
    parse_datetime::parse_datetime(s)?
        .into_zoned()
        .ok_or_else(|| DateTimeError::OutOfRange(s.to_owned()))
}

impl FromStr for DateTime {
    type Err = DateTimeError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let dt = if s.starts_with('@') {
            // Delegate `@<seconds>[.<frac>]` parsing to parse_datetime
            // (the GNU coreutils-compatible parser): it gives algebraic
            // semantics for negative fractions, accepts comma as decimal
            // separator, and preserves the sign on `@-0.f`. Pre-pad a
            // trailing dot (`@123.`) with `0` since parse_datetime rejects
            // a bare dot, and re-package as `Self::Epoch` to keep the
            // `@<secs>.<nanos>` Display round-trip.
            let normalized: Cow<str> = if s.ends_with('.') {
                Cow::Owned(format!("{s}0"))
            } else {
                Cow::Borrowed(s)
            };
            let parsed = parse_datetime::parse_datetime(&*normalized)?;
            let secs = parsed.unix_epoch_second();
            let nanos = parsed.subsec_nanosecond() as u32;
            Self::Epoch(secs, nanos)
        } else if has_timezone_marker(s) {
            Self::Zoned(parse_zoned(s)?)
        } else if s.contains('T') {
            // Time-of-day component present: route to civil::DateTime. Falling
            // back to parse_datetime keeps unusual but acceptable forms working.
            match JiffDateTime::from_str(s) {
                Ok(naive) => Self::Naive(naive),
                Err(_) => Self::Zoned(parse_zoned(s)?),
            }
        } else if s.contains(' ') {
            // Space-separated datetime ("2024-04-01 12:34:56"): try the full datetime
            // first; the Date branch below would silently drop the time part.
            if let Ok(naive) = JiffDateTime::from_str(s) {
                Self::Naive(naive)
            } else if let Ok(date) = JiffDate::from_str(s) {
                Self::Date(date)
            } else {
                Self::Zoned(parse_zoned(s)?)
            }
        } else if let Ok(date) = JiffDate::from_str(s) {
            // No `T` separator: treat as date-only. We branch on `T` first
            // because jiff's `Date::from_str` and `DateTime::from_str` are
            // both lenient about trailing characters.
            Self::Date(date)
        } else {
            Self::Zoned(parse_zoned(s)?)
        };
        if dt.is_representable() {
            Ok(dt)
        } else {
            Err(Self::Err::OutOfRange(s.to_owned()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_datetime_parse_valid() {
        let valid_dt = "2024-03-20T12:34:56";
        let datetime = DateTime::from_str(valid_dt).unwrap();
        assert_eq!(datetime.to_string(), "2024-03-20 12:34:56");
    }

    #[test]
    fn test_datetime_parse_with_timezone() {
        let zoned_dt = "2024-03-20T12:34:56+09:00";
        let datetime = DateTime::from_str(zoned_dt).unwrap();
        assert_eq!(datetime.to_string(), "2024-03-20T12:34:56+09:00[+09:00]");
        let zoned_dt = "2024-03-20T12:34:56Z";
        let datetime = DateTime::from_str(zoned_dt).unwrap();
        assert_eq!(datetime.to_string(), "2024-03-20T12:34:56+00:00[UTC]");
    }

    #[test]
    fn test_datetime_parse_invalid() {
        let invalid_dt = "invalid-datetime";
        assert!(DateTime::from_str(invalid_dt).is_err());
    }

    #[test]
    fn has_timezone_marker_detects_offsets_and_suffixes() {
        assert!(has_timezone_marker("2024-03-20T12:34:56Z"));
        assert!(has_timezone_marker("2024-03-20T12:34:56+09:00"));
        assert!(has_timezone_marker("2024-03-20T12:34:56-05:00"));
        assert!(has_timezone_marker("2024-03-20T12:34:56[Asia/Tokyo]"));
        assert!(!has_timezone_marker("2024-03-20T12:34:56"));
        assert!(!has_timezone_marker("2024-04-01"));
        assert!(!has_timezone_marker("invalid-datetime"));
    }

    #[test]
    fn test_to_system_time_after_epoch() {
        let positive_dt = "2024-03-20T12:34:56Z";
        let datetime = DateTime::from_str(positive_dt).unwrap();
        let system_time = datetime.to_system_time();
        assert!(system_time > UNIX_EPOCH);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn test_to_system_time_before_epoch() {
        let negative_dt = "1969-12-31T23:59:59Z";
        let datetime = DateTime::from_str(negative_dt).unwrap();
        let system_time = datetime.to_system_time();
        assert!(system_time < UNIX_EPOCH);
    }

    #[test]
    fn test_relative_time_format_positive() {
        let datetime = DateTime::from_str("@1234567890").unwrap();
        assert_eq!(datetime.to_string(), "@1234567890.000000000");
    }

    #[test]
    fn test_relative_time_format_negative() {
        let datetime = DateTime::from_str("@-1234567890").unwrap();
        assert_eq!(datetime.to_string(), "@-1234567890.000000000");
    }

    #[test]
    fn test_relative_time_format_tailing_decimal_dot() {
        let datetime = DateTime::from_str("@123.").unwrap();
        assert_eq!(datetime.to_string(), "@123.000000000");
    }

    #[test]
    fn test_relative_time_format_decimal_dot_zeros() {
        let datetime = DateTime::from_str("@123.0").unwrap();
        assert_eq!(datetime.to_string(), "@123.000000000");
    }

    #[test]
    fn test_relative_time_format_decimal_dot_zero_one() {
        let datetime = DateTime::from_str("@123.01").unwrap();
        assert_eq!(datetime.to_string(), "@123.010000000");
    }

    #[test]
    fn test_relative_time_format_decimal_dot() {
        let datetime = DateTime::from_str("@123.456").unwrap();
        assert_eq!(datetime.to_string(), "@123.456000000");
    }

    #[test]
    fn test_relative_time_format_decimal_comma() {
        let datetime = DateTime::from_str("@123,456").unwrap();
        assert_eq!(datetime.to_string(), "@123.456000000");
    }

    #[test]
    fn test_relative_time_format_negative_decimal_dot() {
        let datetime = DateTime::from_str("@-123.456").unwrap();
        assert_eq!(datetime.to_string(), "@-123.456000000");
    }

    #[test]
    fn test_relative_time_format_negative_decimal_comma() {
        let datetime = DateTime::from_str("@-123,456").unwrap();
        assert_eq!(datetime.to_string(), "@-123.456000000");
    }

    #[test]
    fn test_relative_time_format_zero() {
        let datetime = DateTime::from_str("@0").unwrap();
        assert_eq!(datetime.to_string(), "@0.000000000");
    }

    #[test]
    fn test_relative_time_format_negative_one() {
        let datetime = DateTime::from_str("@-1").unwrap();
        assert_eq!(datetime.to_string(), "@-1.000000000");
    }

    #[test]
    fn test_relative_time_format_negative_subsecond() {
        let datetime = DateTime::from_str("@-0.5").unwrap();
        assert_eq!(datetime.to_string(), "@-0.500000000");
    }

    #[test]
    fn test_datetime_parse_and_display_date() {
        let datetime = DateTime::from_str("2024-04-01").unwrap();
        assert_eq!(datetime.to_string(), "2024-04-01");
    }

    #[test]
    fn test_space_separated_datetime_keeps_time() {
        assert_eq!(
            DateTime::from_str("2024-04-01 12:34:56").unwrap(),
            DateTime::from_str("2024-04-01T12:34:56").unwrap()
        );
    }

    #[test]
    fn test_display_round_trip() {
        let dt = DateTime::from_str("2024-03-20T12:34:56").unwrap();
        assert_eq!(DateTime::from_str(&dt.to_string()).unwrap(), dt);
    }

    #[test]
    fn test_to_system_time_naive() {
        let naive = JiffDate::new(2024, 4, 1).unwrap().at(12, 0, 0, 0);
        let datetime = DateTime::Naive(naive);
        let system_time = datetime.to_system_time();
        assert!(system_time > UNIX_EPOCH);
    }

    #[test]
    fn test_bare_date_equals_naive_midnight() {
        let date = JiffDate::new(2024, 4, 1).unwrap();
        assert_eq!(
            DateTime::Date(date).to_system_time(),
            DateTime::Naive(date.at(0, 0, 0, 0)).to_system_time()
        );
    }

    #[test]
    fn test_zone_offset_shifts_instant() {
        // 2024-04-01T00:00:00+09:00 == 2024-03-31T15:00:00Z.
        let zone = jiff::tz::Offset::from_seconds(9 * 3600)
            .unwrap()
            .to_time_zone();
        assert_eq!(
            resolve_civil(JiffDate::new(2024, 4, 1).unwrap().at(0, 0, 0, 0), zone),
            (1711897200, 0)
        );
    }

    #[test]
    fn test_no_silent_utc_fallback() {
        // Independent check: fails on non-UTC machines if resolution
        // silently falls back to UTC.
        let midnight = JiffDate::new(2024, 4, 1).unwrap().at(0, 0, 0, 0);
        let expected = midnight
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .unwrap();
        let ts = expected.timestamp();
        let want = epoch_to_system_time(ts.as_second(), ts.subsec_nanosecond() as u32).unwrap();
        assert_eq!(DateTime::Naive(midnight).to_system_time(), want);
        assert_eq!(
            DateTime::Date(JiffDate::new(2024, 4, 1).unwrap()).to_system_time(),
            want
        );
    }

    #[test]
    fn test_extreme_civil_saturates_to_max() {
        // Convertible in no real zone: must saturate, not panic.
        let dt = DateTime::from_str("9999-12-31T23:59:59").unwrap();
        let max = jiff::Timestamp::MAX;
        let want = UNIX_EPOCH
            + std::time::Duration::from_secs(max.as_second() as u64)
            + std::time::Duration::from_nanos(max.subsec_nanosecond() as u64);
        assert_eq!(dt.to_system_time(), want);
    }

    #[test]
    fn test_to_system_time_date() {
        let date = JiffDate::new(2024, 4, 1).unwrap();
        let datetime = DateTime::Date(date);
        let system_time = datetime.to_system_time();
        assert!(system_time > UNIX_EPOCH);
    }

    #[test]
    fn test_to_system_time_epoch() {
        let datetime = DateTime::Epoch(1234567890, 0);
        let system_time = datetime.to_system_time();
        assert!(system_time > UNIX_EPOCH);
    }

    #[test]
    fn test_to_system_time_epoch_negative_subsecond() {
        let dt = DateTime::from_str("@-0.5").unwrap();
        assert_eq!(
            dt.to_system_time(),
            UNIX_EPOCH - std::time::Duration::from_millis(500)
        );
    }

    #[test]
    fn test_to_system_time_epoch_negative_with_fraction() {
        let dt = DateTime::from_str("@-1.5").unwrap();
        assert_eq!(
            dt.to_system_time(),
            UNIX_EPOCH - std::time::Duration::from_millis(1500)
        );
    }

    #[test]
    fn test_to_system_time_epoch_negative_multi_second_fraction() {
        let dt = DateTime::from_str("@-123.456").unwrap();
        assert_eq!(
            dt.to_system_time(),
            UNIX_EPOCH - std::time::Duration::from_millis(123_456)
        );
    }

    #[test]
    fn test_epoch_extreme_values_rejected() {
        assert!(matches!(
            DateTime::from_str("@9223372036854775807"),
            Err(DateTimeError::ParseDateTime(_))
        ));
        assert!(matches!(
            DateTime::from_str("@-9223372036854775808"),
            Err(DateTimeError::ParseDateTime(_))
        ));
    }

    #[test]
    fn test_extreme_naive_rejected() {
        // jiff's civil::DateTime is constrained to year ±9999, so extreme
        // values that the historical chrono parser used to accept (e.g.
        // +200000) bounce out at parse time on every platform now.
        assert!(DateTime::from_str("+200000-01-01T00:00:00").is_err());
    }

    #[test]
    fn test_year_9999_accepted() {
        // Within jiff's civil DateTime range, the parse succeeds and the
        // resulting SystemTime is far past UNIX_EPOCH in any time zone.
        let dt = DateTime::from_str("9999-12-30").unwrap();
        assert!(dt.to_system_time() > UNIX_EPOCH);
    }
}
