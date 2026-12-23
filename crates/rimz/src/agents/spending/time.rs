pub(in crate::agents) fn iso_to_unix_ms(ts: &str) -> Option<u64> {
    let timestamp: jiff::Timestamp = ts.parse().ok()?;
    u64::try_from(timestamp.as_millisecond()).ok()
}

pub fn unix_secs_now() -> u64 {
    crate::utils::time::unix_now_ms() / 1_000
}

pub fn utc_date(secs: u64) -> String {
    civil_date_from_epoch_days((secs / 86_400) as i64)
}

pub(crate) fn iso_to_unix_secs(ts: &str) -> Option<u64> {
    let bytes = ts.as_bytes();
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year: i64 = ts.get(0..4)?.parse().ok()?;
    let month: i64 = ts.get(5..7)?.parse().ok()?;
    let day: i64 = ts.get(8..10)?.parse().ok()?;
    let (hour, min, sec, tz_start) = parse_time_of_day(bytes);
    let secs = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + min * 60 + sec
        - timezone_offset_secs(&bytes[tz_start..]);
    u64::try_from(secs).ok()
}

fn parse_time_of_day(bytes: &[u8]) -> (i64, i64, i64, usize) {
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ')) {
        return (0, 0, 0, 10);
    }
    let Some(hour) = two_digits(bytes, 11) else {
        return (0, 0, 0, 10);
    };
    if bytes.get(13) != Some(&b':') {
        return (hour, 0, 0, 13);
    }
    let Some(min) = two_digits(bytes, 14) else {
        return (hour, 0, 0, 13);
    };
    if bytes.get(16) != Some(&b':') {
        return (hour, min, 0, 16);
    }
    let Some(sec) = two_digits(bytes, 17) else {
        return (hour, min, 0, 16);
    };
    (hour, min, sec, 19)
}

fn timezone_offset_secs(tail: &[u8]) -> i64 {
    let Some(idx) = tail
        .iter()
        .position(|&b| matches!(b, b'+' | b'-' | b'Z' | b'z'))
    else {
        return 0;
    };
    let sign = match tail[idx] {
        b'-' => -1,
        b'+' => 1,
        _ => return 0,
    };
    let hours = two_digits(tail, idx + 1).unwrap_or(0);
    let minute_start = if tail.get(idx + 3) == Some(&b':') {
        idx + 4
    } else {
        idx + 3
    };
    let minutes = two_digits(tail, minute_start).unwrap_or(0);
    sign * (hours * 3_600 + minutes * 60)
}

fn two_digits(bytes: &[u8], start: usize) -> Option<i64> {
    match (bytes.get(start), bytes.get(start + 1)) {
        (Some(h), Some(l)) if h.is_ascii_digit() && l.is_ascii_digit() => {
            Some(i64::from((h - b'0') * 10 + (l - b'0')))
        }
        _ => None,
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_date_from_epoch_days(z: i64) -> String {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::{iso_to_unix_secs, utc_date};

    #[test]
    fn utc_date_formats_epoch_leap_day_and_year_end() {
        let cases = [
            (0, "1970-01-01"),
            (1_709_164_800, "2024-02-29"),
            (1_709_251_199, "2024-02-29"),
            (1_767_225_599, "2025-12-31"),
            (1_767_225_600, "2026-01-01"),
            (253_402_210_800, "9999-12-30"),
            (253_402_300_799, "9999-12-31"),
            (253_402_300_800, "10000-01-01"),
        ];
        let actual: Vec<_> = cases
            .iter()
            .map(|&(secs, _)| (secs, utc_date(secs)))
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|&(secs, date)| (secs, date.to_owned()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn utc_date_past_year_9999_does_not_parse_back() {
        assert_eq!(
            iso_to_unix_secs(&utc_date(253_402_300_800)),
            None,
            "a row stamped past year 9999 must stay out of the spend totals"
        );
    }

    #[test]
    fn applies_explicit_timezone_offsets_and_defaults_to_utc() {
        let utc = iso_to_unix_secs("2026-01-01T10:00:00.000Z").unwrap();
        assert_eq!(
            iso_to_unix_secs("2026-01-01T12:00:00+02:00").unwrap(),
            utc,
            "+02:00 is two hours ahead of UTC"
        );
        assert_eq!(
            iso_to_unix_secs("2026-01-01T05:00:00-05:00").unwrap(),
            utc,
            "-05:00 is five hours behind UTC"
        );
        assert_eq!(
            iso_to_unix_secs("2026-01-01T12:00:00+0200").unwrap(),
            utc,
            "compact offset without a colon"
        );
        assert_eq!(
            iso_to_unix_secs("2026-01-01T12:00:00.500+02:00").unwrap(),
            utc,
            "fractional seconds ahead of the offset"
        );
        assert_eq!(
            iso_to_unix_secs("2026-01-01T10:00:00").unwrap(),
            utc,
            "missing zone defaults to UTC"
        );
        assert_eq!(
            iso_to_unix_secs("2026-01-01T00:00:00Z").unwrap(),
            iso_to_unix_secs("2026-01-01").unwrap(),
            "bare date defaults to UTC midnight"
        );
    }

    #[test]
    fn applies_timezone_offsets_when_seconds_are_omitted() {
        let cases = [
            ("2026-01-01T10:00+02:00", "2026-01-01T08:00:00Z"),
            ("2026-01-01T10:00-05:00", "2026-01-01T15:00:00Z"),
            ("2026-01-01T10:00+0200", "2026-01-01T08:00:00Z"),
            ("2026-01-01T10:00Z", "2026-01-01T10:00:00Z"),
            ("2026-01-01T10:00", "2026-01-01T10:00:00Z"),
            ("2026-01-01T10+02:00", "2026-01-01T08:00:00Z"),
            ("2026-01-01 10:00+02:00", "2026-01-01T08:00:00Z"),
            ("2026-01-01+02:00", "2025-12-31T22:00:00Z"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                iso_to_unix_secs(input),
                iso_to_unix_secs(expected),
                "offset parsing without full HH:MM:SS failed for {input}"
            );
        }
    }

    #[test]
    fn iso_to_unix_secs_rejects_malformed_date_prefixes() {
        for malformed in [
            "2026/01/01T10:00:00Z",
            "2026-01/01T10:00:00Z",
            "2026-01",
            "abcd-01-01T10:00:00Z",
            "2026-xx-01T10:00:00Z",
            "2026-01-xxT10:00:00Z",
        ] {
            assert_eq!(
                iso_to_unix_secs(malformed),
                None,
                "malformed date prefix must return None: {malformed}"
            );
        }
    }
}
