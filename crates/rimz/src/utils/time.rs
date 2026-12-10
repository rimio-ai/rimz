//! Wall clock and parsers for compact, human-authored time values across RimZ domains.
//! [`unix_now_ms`] is the crate's one Unix-millisecond clock.

use std::num::ParseIntError;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn unix_now_ms() -> u64 {
    #[cfg(test)]
    if let Some(now) = pinned_clock() {
        return now.as_millisecond().max(0) as u64;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
thread_local! {
    static REPLAY_CLOCK: std::cell::Cell<Option<jiff::Timestamp>> =
        const { std::cell::Cell::new(None) };
}

/// RAII guard restoring the calling thread's replay clock on drop.
#[cfg(test)]
pub(crate) struct ReplayClockGuard {
    previous: Option<jiff::Timestamp>,
}

#[cfg(test)]
impl Drop for ReplayClockGuard {
    fn drop(&mut self) {
        REPLAY_CLOCK.with(|cell| cell.set(self.previous));
    }
}

/// Pin wall-clock reads on the calling thread to `now` until the guard drops.
#[cfg(test)]
pub(crate) fn pin_clock(now: jiff::Timestamp) -> ReplayClockGuard {
    let previous = REPLAY_CLOCK.with(|cell| cell.replace(Some(now)));
    ReplayClockGuard { previous }
}

/// Currently pinned replay clock on the calling thread, if any.
#[cfg(test)]
pub(crate) fn pinned_clock() -> Option<jiff::Timestamp> {
    REPLAY_CLOCK.with(std::cell::Cell::get)
}

/// Format a wall-clock timestamp in local time, including its UTC offset.
pub fn format_local_timestamp(timestamp: jiff::Timestamp) -> String {
    timestamp
        .to_zoned_datetime(jiff::tz::TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S %:z")
        .to_string()
}

/// A nonnegative duration floored to its largest unit: seconds, minutes, hours, or days.
pub(crate) fn format_duration_coarse(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// A duration suffix RimZ accepts at a particular input boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationUnit {
    UnitlessSecond,
    Millisecond,
    Second,
    Minute,
    Hour,
    Day,
}

impl DurationUnit {
    const fn suffix(self) -> &'static str {
        match self {
            Self::UnitlessSecond => "",
            Self::Millisecond => "ms",
            Self::Second => "s",
            Self::Minute => "m",
            Self::Hour => "h",
            Self::Day => "d",
        }
    }

    const fn duration(self, amount: u64) -> Duration {
        match self {
            Self::UnitlessSecond | Self::Second => Duration::from_secs(amount),
            Self::Millisecond => Duration::from_millis(amount),
            Self::Minute => Duration::from_secs(amount.saturating_mul(60)),
            Self::Hour => Duration::from_secs(amount.saturating_mul(3_600)),
            Self::Day => Duration::from_secs(amount.saturating_mul(86_400)),
        }
    }
}

/// A validated local wall-clock hour and minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockTime {
    hour: u8,
    minute: u8,
}

impl ClockTime {
    pub(crate) const fn hour(self) -> u8 {
        self.hour
    }

    pub(crate) const fn minute(self) -> u8 {
        self.minute
    }
}

impl FromStr for ClockTime {
    type Err = TimeInputErr;

    fn from_str(value: &str) -> Result<Self> {
        let invalid = || TimeInputErr::InvalidClockTime {
            value: value.to_owned(),
        };
        let (hh, mm) = value.trim().split_once(':').ok_or_else(invalid)?;
        let hour: u8 = hh.parse().map_err(|_| invalid())?;
        let minute: u8 = mm.parse().map_err(|_| invalid())?;
        if hour > 23 || minute > 59 {
            return Err(invalid());
        }
        Ok(Self { hour, minute })
    }
}

/// A weekday by its English name or a common abbreviation, in any case.
fn parse_weekday(token: &str) -> Option<jiff::civil::Weekday> {
    use jiff::civil::Weekday;
    match token.trim().to_ascii_lowercase().as_str() {
        "mon" | "monday" => Some(Weekday::Monday),
        "tue" | "tues" | "tuesday" => Some(Weekday::Tuesday),
        "wed" | "weds" | "wednesday" => Some(Weekday::Wednesday),
        "thu" | "thur" | "thurs" | "thursday" => Some(Weekday::Thursday),
        "fri" | "friday" => Some(Weekday::Friday),
        "sat" | "saturday" => Some(Weekday::Saturday),
        "sun" | "sunday" => Some(Weekday::Sunday),
        _ => None,
    }
}

/// A wall-clock time on a calendar: `HH:MM`, `<weekday> HH:MM`, or `YYYY-MM-DD HH:MM`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarAt {
    Daily(ClockTime),
    Weekly(jiff::civil::Weekday, ClockTime),
    Dated(jiff::civil::Date, ClockTime),
}

impl CalendarAt {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (day, time) = match trimmed.split_once(' ') {
            Some((day, time)) => (Some(day), time),
            None => (None, trimmed),
        };
        if time.starts_with(char::is_whitespace) {
            return None;
        }
        let time = time.parse::<ClockTime>().ok()?;
        let Some(day) = day else {
            return Some(Self::Daily(time));
        };
        if let Some(weekday) = parse_weekday(day) {
            return Some(Self::Weekly(weekday, time));
        }
        let is_iso_date = day.len() == 10
            && day.bytes().enumerate().all(|(index, byte)| match index {
                4 | 7 => byte == b'-',
                _ => byte.is_ascii_digit(),
            });
        let date = is_iso_date.then(|| day.parse().ok()).flatten()?;
        Some(Self::Dated(date, time))
    }

    /// The instant in `now`'s zone: a daily or weekly time's first strictly after `now`, a
    /// dated time as written, past or not. A time that repeats when clocks fall back means its
    /// earlier occurrence, or its later one when only the later is still ahead of `now`.
    pub(crate) fn resolve(self, now: &jiff::ZonedDateTime) -> Option<jiff::Timestamp> {
        let civil = |date: jiff::civil::Date, time: ClockTime| {
            date.at(time.hour() as i8, time.minute() as i8, 0, 0)
        };
        let at = |date: jiff::civil::Date, time: ClockTime| {
            civil(date, time)
                .to_zoned_datetime(now.time_zone().clone())
                .ok()
                .map(|zoned| zoned.timestamp())
        };
        // In a fold `at` takes the earlier occurrence; elsewhere this equals `at`.
        let later_at = |date: jiff::civil::Date, time: ClockTime| {
            now.time_zone()
                .to_ambiguous_zoned_datetime(civil(date, time))
                .later()
                .ok()
                .map(|zoned| zoned.timestamp())
        };
        let (weekday, time) = match self {
            Self::Dated(date, time) => return at(date, time),
            Self::Daily(time) => (None, time),
            Self::Weekly(weekday, time) => (Some(weekday), time),
        };
        let mut date = now.date();
        loop {
            if weekday.is_none_or(|weekday| date.weekday() == weekday) {
                let candidate = at(date, time)?;
                if candidate > now.timestamp() {
                    return Some(candidate);
                }
                if let Some(later) = later_at(date, time)
                    && later > now.timestamp()
                {
                    return Some(later);
                }
            }
            date = date.tomorrow().ok()?;
        }
    }
}

/// A one-shot time as `at` takes it: a delay above zero (`30m`, `2h`) or a clock time. The two
/// forms never meet, since a clock time always holds `:` and a delay never does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnceAt {
    Delay(Duration),
    Clock(CalendarAt),
}

impl OnceAt {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.contains(':') {
            return CalendarAt::parse(raw).map(Self::Clock);
        }
        parse_compact_duration(raw)
            .ok()
            .filter(|delay| !delay.is_zero())
            .map(Self::Delay)
    }
}

/// Failures while parsing RimZ's compact duration and wall-clock inputs.
#[derive(Clone, Debug, thiserror::Error)]
pub enum TimeInputErr {
    #[error("duration is empty")]
    EmptyDuration,
    #[error("unknown duration unit `{unit}`; use {allowed}")]
    UnknownDurationUnit { unit: String, allowed: String },
    #[error("duration `{value}` is not an integer: {source}")]
    InvalidDurationInteger {
        value: String,
        #[source]
        source: ParseIntError,
    },
    #[error("duration `{value}` is longer than the {maximum} maximum")]
    DurationTooLong { value: String, maximum: String },
    #[error("invalid 24-hour time `{value}`; use HH:MM")]
    InvalidClockTime { value: String },
}

pub(crate) type Result<T> = std::result::Result<T, TimeInputErr>;

/// Parse `<n><unit>` against the units accepted by one input boundary.
pub fn parse_duration_units(raw: &str, allowed: &[DurationUnit]) -> Result<Duration> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TimeInputErr::EmptyDuration);
    }
    let suffix_start = trimmed
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let (digits, suffix) = trimmed.split_at(suffix_start);
    let unit = allowed
        .iter()
        .copied()
        .find(|unit| unit.suffix() == suffix)
        .ok_or_else(|| TimeInputErr::UnknownDurationUnit {
            unit: suffix.to_owned(),
            allowed: allowed
                .iter()
                .map(|unit| unit.suffix())
                .collect::<Vec<_>>()
                .join("/"),
        })?;
    let amount = digits
        .parse::<u64>()
        .map_err(|source| TimeInputErr::InvalidDurationInteger {
            value: raw.to_owned(),
            source,
        })?;
    Ok(unit.duration(amount))
}

/// Parse one whole number and one of `s`/`m`/`h`/`d`, the grammar of a supervised run's
/// deadline ladder and of durable-record durations.
pub fn parse_compact_duration(raw: &str) -> Result<Duration> {
    parse_duration_units(
        raw,
        &[
            DurationUnit::Second,
            DurationUnit::Minute,
            DurationUnit::Hour,
            DurationUnit::Day,
        ],
    )
}

/// Render a span in the largest of `d`/`h`/`m`/`s` that divides it exactly,
/// the inverse of [`parse_duration_units`] for whole seconds.
pub fn format_duration_compact(duration: Duration) -> String {
    let seconds = duration.as_secs();
    for (unit, factor) in [("d", 86_400), ("h", 3_600), ("m", 60)] {
        if seconds >= factor && seconds.is_multiple_of(factor) {
            return format!("{}{unit}", seconds / factor);
        }
    }
    format!("{seconds}s")
}

/// Render a bound as whole seconds or floored whole milliseconds.
/// Unlike [`format_duration_compact`], this is exact to the millisecond and never
/// rolls up to minutes. It is for display, not the durable-record format.
pub fn format_duration_bound(duration: Duration) -> String {
    if duration.subsec_nanos() == 0 {
        return format!("{}s", duration.as_secs());
    }
    format!("{}ms", duration.as_millis())
}

/// Serde adapters for compact, whole-second durations in durable records.
pub(crate) mod duration_serde {
    use crate::utils::time::{
        Result, TimeInputErr, format_duration_compact, parse_compact_duration,
    };
    use serde::{Deserialize, Serialize};
    use std::time::Duration;

    #[derive(Clone, Copy, Serialize, Deserialize)]
    #[serde(try_from = "String", into = "String")]
    struct CompactDuration(Duration);

    impl TryFrom<String> for CompactDuration {
        type Error = TimeInputErr;

        fn try_from(value: String) -> Result<Self> {
            parse_compact_duration(&value).map(Self)
        }
    }

    impl From<CompactDuration> for String {
        fn from(value: CompactDuration) -> Self {
            format_duration_compact(value.0)
        }
    }

    pub(crate) mod optional {
        use crate::utils::time::duration_serde::CompactDuration;
        use serde::{Deserialize, Deserializer, Serialize, Serializer};
        use std::time::Duration;

        pub(crate) fn serialize<S: Serializer>(
            value: &Option<Duration>,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            value.map(CompactDuration).serialize(serializer)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> std::result::Result<Option<Duration>, D::Error> {
            Option::<CompactDuration>::deserialize(deserializer)
                .map(|value| value.map(|value| value.0))
        }
    }

    pub(crate) mod list {
        use crate::utils::time::duration_serde::CompactDuration;
        use serde::{Deserialize, Deserializer, Serialize, Serializer};
        use std::time::Duration;

        pub(crate) fn serialize<S: Serializer>(
            value: &[Duration],
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            value
                .iter()
                .copied()
                .map(CompactDuration)
                .collect::<Vec<_>>()
                .serialize(serializer)
        }

        pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> std::result::Result<Vec<Duration>, D::Error> {
            Vec::<CompactDuration>::deserialize(deserializer)
                .map(|values| values.into_iter().map(|value| value.0).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_duration_compact_picks_the_largest_exact_unit() {
        for (secs, expected) in [
            (7 * 86_400, "7d"),
            (36 * 3_600, "36h"),
            (90 * 60, "90m"),
            (45, "45s"),
            (0, "0s"),
        ] {
            assert_eq!(format_duration_compact(Duration::from_secs(secs)), expected);
        }
    }

    #[test]
    fn format_duration_bound_keeps_seconds_or_floors_milliseconds() {
        for (duration, expected) in [
            (Duration::from_millis(500), "500ms"),
            (Duration::from_millis(1500), "1500ms"),
            (Duration::from_secs(8), "8s"),
            (Duration::from_secs(60), "60s"),
            (Duration::ZERO, "0s"),
            (Duration::from_nanos(137_482_913), "137ms"),
            (Duration::from_micros(400), "0ms"),
            (Duration::from_micros(1_000_400), "1000ms"),
        ] {
            assert_eq!(format_duration_bound(duration), expected, "{duration:?}");
        }
    }

    const SMH: &[DurationUnit] = &[
        DurationUnit::Second,
        DurationUnit::Minute,
        DurationUnit::Hour,
    ];

    #[test]
    fn duration_units_parse_and_reject_by_allowed_set() {
        assert_eq!(parse_duration_units("30s", SMH).unwrap().as_secs(), 30);
        assert_eq!(parse_duration_units("5m", SMH).unwrap().as_secs(), 300);
        assert_eq!(parse_duration_units("1h", SMH).unwrap().as_secs(), 3_600);
        assert_eq!(
            parse_duration_units("7d", &[DurationUnit::Day])
                .unwrap()
                .as_secs(),
            7 * 86_400
        );
        for raw in ["30d", "30", ""] {
            assert!(parse_duration_units(raw, SMH).is_err(), "{raw}");
        }
    }

    #[test]
    fn unitless_seconds_are_accepted_only_when_enabled() {
        let allowed = [DurationUnit::Second, DurationUnit::UnitlessSecond];
        assert_eq!(parse_duration_units("30", &allowed).unwrap().as_secs(), 30);
        assert!(parse_duration_units("30", &[DurationUnit::Second]).is_err());
    }

    #[test]
    fn multi_character_units_are_parsed_without_caller_special_cases() {
        assert_eq!(
            parse_duration_units("500ms", &[DurationUnit::Millisecond]).unwrap(),
            Duration::from_millis(500)
        );
        assert!(parse_duration_units("500ms", &[DurationUnit::Second]).is_err());
    }

    #[test]
    fn clock_time_is_typed_and_range_checked() {
        let time = " 08:30 ".parse::<ClockTime>().unwrap();
        assert_eq!((time.hour(), time.minute()), (8, 30));
        for raw in ["", "8", "24:00", "23:60", "noon"] {
            assert!(raw.parse::<ClockTime>().is_err(), "{raw}");
        }
    }

    #[test]
    fn calendar_time_in_a_fall_back_fold_takes_the_occurrence_still_ahead() {
        let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
        let at = |instant: &str| {
            instant
                .parse::<jiff::Timestamp>()
                .unwrap()
                .to_zoned_datetime(zone.clone())
        };
        let daily = CalendarAt::parse("01:30").unwrap();
        let resolve = |now: &str| daily.resolve(&at(now)).unwrap().to_string();
        assert_eq!(
            resolve("2026-11-01T06:15:00Z"),
            "2026-11-01T06:30:00Z",
            "01:30 EDT (05:30Z) is past and 01:30 EST (06:30Z) is ahead: take the second",
        );
        assert_eq!(
            resolve("2026-11-01T05:00:00Z"),
            "2026-11-01T05:30:00Z",
            "both occurrences ahead: take the first",
        );
        assert_eq!(
            resolve("2026-11-01T07:00:00Z"),
            "2026-11-02T06:30:00Z",
            "both occurrences past: take the next day",
        );
        let weekly = CalendarAt::parse("sun 01:30").unwrap();
        let now = at("2026-11-01T06:15:00Z");
        assert_eq!(
            weekly.resolve(&now).unwrap().to_string(),
            "2026-11-01T06:30:00Z"
        );
    }

    #[test]
    fn replay_clock_pins_unix_now_ms_and_restores_on_drop() {
        assert_eq!(pinned_clock(), None);
        let pinned = "2016-04-05T06:07:08.900Z"
            .parse::<jiff::Timestamp>()
            .unwrap();
        let expected_ms = pinned.as_millisecond() as u64;
        {
            let _guard = pin_clock(pinned);
            assert_eq!(pinned_clock(), Some(pinned));
            assert_eq!(unix_now_ms(), expected_ms);
            let nested = "2036-01-02T03:04:05.000Z"
                .parse::<jiff::Timestamp>()
                .unwrap();
            {
                let _inner = pin_clock(nested);
                assert_eq!(pinned_clock(), Some(nested));
                assert_eq!(unix_now_ms(), nested.as_millisecond() as u64);
            }
            assert_eq!(pinned_clock(), Some(pinned));
            assert_eq!(unix_now_ms(), expected_ms);
        }
        assert_eq!(pinned_clock(), None);
        assert_ne!(unix_now_ms(), expected_ms);
    }
}
