use jiff::Timestamp;

use crate::agents::RateLimitWindow;

pub fn local_clock(at: Timestamp, now: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    let at = at.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let format = if at.date() == today {
        "%H:%M"
    } else if at
        .date()
        .since(today)
        .is_ok_and(|span| span.get_days().abs() <= 6)
    {
        "%a %H:%M"
    } else {
        "%Y-%m-%d %H:%M"
    };
    at.strftime(format).to_string()
}

pub fn held_start(since: Timestamp, gives_up_at: Option<Timestamp>, now: Timestamp) -> String {
    let mut text = format!("held {}", age_short(since, now));
    if let Some(until) = gives_up_at {
        text.push_str(&format!(
            ", gives up {}",
            local_clock(until, now, &jiff::tz::TimeZone::system())
        ));
    }
    text
}

pub fn fmt_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1023.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value.fract() == 0.0 || value * 10.0 >= 99.5 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub fn command_preview(command: &str) -> std::borrow::Cow<'_, str> {
    let count = command.chars().count();
    if count <= 120 {
        return std::borrow::Cow::Borrowed(command);
    }
    let start = command.chars().take(60).collect::<String>();
    let end = command.chars().skip(count - 59).collect::<String>();
    std::borrow::Cow::Owned(format!("{start}…{end}"))
}

pub(crate) fn expiry_label(remaining: jiff::SignedDuration) -> String {
    let seconds = remaining.as_secs().max(0);
    if seconds >= 86_400 {
        format!("{}d", seconds / 86_400)
    } else if seconds >= 3_600 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}m", seconds / 60)
    }
}

pub fn reset_countdown(deadline: Timestamp, now: Timestamp) -> String {
    reset_secs(deadline.duration_since(now).as_secs().max(0) as u64)
}

pub(crate) fn run_duration(seconds: i64) -> String {
    if seconds < 3_600 {
        crate::utils::time::format_duration_coarse(seconds)
    } else {
        reset_secs(seconds as u64)
    }
}

fn reset_secs(seconds: u64) -> String {
    if seconds >= 86_400 {
        format!("{}d{:02}h", seconds / 86_400, seconds % 86_400 / 3_600)
    } else {
        format!("{}h{:02}m", seconds / 3_600, seconds % 3_600 / 60)
    }
}

pub fn window_label(window: &RateLimitWindow) -> String {
    if let Some(scope) = &window.scope {
        return scope.label.clone();
    }
    match window.duration_mins {
        Some(mins) => window_duration_label(mins),
        None => "usage".to_owned(),
    }
}

pub(crate) fn window_duration_label(mins: u32) -> String {
    if (40_320..=44_640).contains(&mins) {
        "mo".to_owned()
    } else {
        duration_label(mins.into())
    }
}

pub fn duration_label(mins: u64) -> String {
    if mins.is_multiple_of(24 * 60) {
        format!("{}d", mins / (24 * 60))
    } else if mins.is_multiple_of(60) {
        format!("{}h", mins / 60)
    } else {
        format!("{mins}m")
    }
}

pub fn age_label(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

pub fn age_short(ts: Timestamp, now: Timestamp) -> String {
    age_label(now.duration_since(ts).as_secs().max(0) as u64)
}

pub fn rel_until(ts: Timestamp, now: Timestamp) -> String {
    let until = ts.duration_since(now);
    if until.is_negative() || until.is_zero() {
        return "due".to_owned();
    }
    let secs = until.as_secs().max(0) as u64;
    if secs < 60 {
        format!("in {secs}s")
    } else if secs < 3_600 {
        format!("in {}m", secs / 60)
    } else if secs < 86_400 {
        let (hours, minutes) = (secs / 3_600, secs % 3_600 / 60);
        if minutes == 0 {
            format!("in {hours}h")
        } else {
            format!("in {hours}h {minutes}m")
        }
    } else {
        format!("in {}d", secs / 86_400)
    }
}

pub fn home_relative(path: &str) -> String {
    let home = crate::utils::env::var_os("HOME");
    home_relative_to(home.as_ref().and_then(|home| home.to_str()), path)
}

pub fn home_relative_to(home: Option<&str>, path: &str) -> String {
    home.and_then(|home| abbreviate_home(home, path))
        .unwrap_or_else(|| path.to_owned())
}

fn abbreviate_home(home: &str, path: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    if path == home {
        return Some("~".to_owned());
    }
    let rest = path.strip_prefix(home)?.strip_prefix('/')?;
    Some(format!("~/{rest}"))
}

pub fn home_relative_path(path: &std::path::Path) -> String {
    let home = crate::utils::env::var_os("HOME");
    home_relative_path_to(home.as_ref().and_then(|home| home.to_str()), path)
}

pub fn home_relative_path_to(home: Option<&str>, path: &std::path::Path) -> String {
    let lexical = crate::utils::path::normalize_path_lexical(path)
        .to_string_lossy()
        .into_owned();
    let Some(home) = home else {
        return lexical;
    };
    abbreviate_home(home, &lexical)
        .or_else(|| abbreviate_canonical(home, &lexical))
        .unwrap_or(lexical)
}

fn abbreviate_canonical(home: &str, lexical: &str) -> Option<String> {
    if home.is_empty() || !std::path::Path::new(lexical).is_absolute() {
        return None;
    }
    let canonical = std::fs::canonicalize(lexical).ok()?;
    let canonical = canonical.to_str()?;
    abbreviate_home(home, canonical).or_else(|| {
        let canonical_home = std::fs::canonicalize(home).ok()?;
        abbreviate_home(canonical_home.to_str()?, canonical)
    })
}

pub fn one_line(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn checkout_name(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub fn rel_age(at: Timestamp, now: Timestamp) -> String {
    let age = now.duration_since(at);
    if age.is_negative() {
        return "now".to_owned();
    }
    format!("{} ago", age_label(age.as_secs().max(0) as u64))
}

pub(crate) fn cpu_duration(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}h {:02}m {:02}s",
            seconds / 3_600,
            (seconds % 3_600) / 60,
            seconds % 60
        )
    }
}

pub fn active_duration(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    if seconds < 3_600 {
        return format!("{}m", seconds / 60);
    }
    reset_secs(seconds)
}

pub fn dollars2(usd: f64) -> String {
    let cents = (usd.max(0.0) * 100.0).round() as u64;
    format!("${}.{:02}", group_thousands(cents / 100), cents % 100)
}

pub(crate) fn dollars_estimate(usd: f64) -> Option<String> {
    if usd < 0.005 {
        return None;
    }
    let scale = 10_f64.powf(1.0 - usd.log10().floor());
    let rounded = (usd * scale).round() / scale;
    Some(if rounded < 10.0 {
        format!("~{}", dollars2(rounded))
    } else {
        format!("~${rounded:.0}")
    })
}

pub(crate) fn dollars_cap(usd: f64) -> String {
    let cents = (usd.max(0.0) * 100.0).round() as u64;
    if cents.is_multiple_of(100) {
        format!("${}", group_thousands(cents / 100))
    } else {
        dollars2(usd)
    }
}

fn currency_symbol(currency: &str) -> std::borrow::Cow<'static, str> {
    match currency {
        "USD" => std::borrow::Cow::Borrowed("$"),
        "CNY" => std::borrow::Cow::Borrowed("¥"),
        other => std::borrow::Cow::Owned(format!("{other} ")),
    }
}

fn compact_positive_money(symbol: &str, amount: f64) -> String {
    let amount = amount.max(0.0);
    if amount < 10.0 {
        let cents = (amount * 100.0 + 1e-9).floor() as u64;
        if cents.is_multiple_of(100) {
            return format!("{symbol}{}", cents / 100);
        }
        return format!("{symbol}{}.{:02}", cents / 100, cents % 100);
    }
    if amount < 100_000.0 {
        return format!("{symbol}{}", group_thousands(amount.floor() as u64));
    }
    if amount < 1_000_000.0 {
        return format!("{symbol}{:.0}k", (amount / 1_000.0).floor());
    }
    format!("{symbol}{:.1}M", (amount / 100_000.0).floor() / 10.0)
}

pub fn currency2(currency: &str, amount: f64) -> String {
    let sym = currency_symbol(currency);
    if !amount.is_finite() || amount == 0.0 {
        return format!("{sym}0.00");
    }
    if amount > 0.0 {
        let cents = (amount * 100.0 + 1e-9).floor() as u64;
        if cents == 0 {
            return format!("<{sym}0.01");
        }
        return format!("{sym}{}.{:02}", group_thousands(cents / 100), cents % 100);
    }
    let cents = ((-amount) * 100.0 + 1e-9).floor() as u64;
    let cents = cents.max(1);
    format!("-{sym}{}.{:02}", group_thousands(cents / 100), cents % 100)
}

pub(crate) fn currency_left(currency: &str, amount: f64) -> String {
    let sym = currency_symbol(currency);
    if !amount.is_finite() || amount == 0.0 {
        return format!("{sym}0");
    }
    if amount > 0.0 {
        if amount < 10.0 && ((amount * 100.0 + 1e-9).floor() as u64) == 0 {
            return format!("<{sym}0.01");
        }
        return compact_positive_money(&sym, amount);
    }
    let abs = -amount;
    if abs < 0.01 {
        return format!("-{sym}0.01");
    }
    format!("-{}", compact_positive_money(&sym, abs))
}

pub(crate) fn dollars_left(usd: f64) -> String {
    compact_positive_money("$", usd)
}

pub fn group_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn compact_count(value: u64) -> String {
    if value < 1_000 {
        value.to_string()
    } else if value < 1_000_000 {
        format!("{}k", value / 1_000)
    } else if value < 1_000_000_000 {
        format!("{}M", value / 1_000_000)
    } else {
        format!("{}B", value / 1_000_000_000)
    }
}

pub fn format_compact_duration(mut seconds: u64) -> String {
    let mut rendered = String::new();
    for (unit_seconds, suffix) in [(86_400, "d"), (3_600, "h"), (60, "m")] {
        let amount = seconds / unit_seconds;
        if amount > 0 {
            rendered.push_str(&format!("{amount}{suffix}"));
            seconds %= unit_seconds;
        }
    }
    if seconds > 0 || rendered.is_empty() {
        rendered.push_str(&format!("{seconds}s"));
    }
    rendered
}

pub(crate) fn refill_in(at: Timestamp, now: Timestamp, tz: &jiff::tz::TimeZone) -> String {
    let minutes = u64::try_from(at.duration_since(now).as_secs())
        .unwrap_or(0)
        .div_ceil(60);
    let wait = match (minutes / 60, minutes % 60) {
        (0, minutes) => format!("{minutes}m"),
        (hours @ 24.., _) => format!("{hours}h"),
        (hours, minutes) => format!("{hours}h{minutes:02}m"),
    };
    let local = at.to_zoned_datetime(tz.clone());
    let today = now.to_zoned_datetime(tz.clone()).date();
    let day = match today.tomorrow() {
        Ok(tomorrow) if local.date() == tomorrow => " tomorrow".to_owned(),
        _ if local.date() > today => format!(" on {}", local.strftime("%Y-%m-%d")),
        _ => String::new(),
    };
    format!("{wait} (at {}{day})", local.strftime("%H:%M %:z"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refill_in_rounds_up_to_the_minute_and_names_a_later_day() {
        let tz = jiff::tz::TimeZone::fixed(jiff::tz::offset(1));
        let now: Timestamp = "2026-11-11T16:55:00Z".parse().unwrap();
        let refills = [
            "2026-11-11T17:42:30Z",
            "2026-11-11T20:00:00Z",
            "2026-11-11T17:55:00Z",
            "2026-11-12T03:00:00Z",
            "2026-11-13T00:00:00Z",
            "2026-11-14T09:00:00Z",
        ];
        assert_eq!(
            refills.map(|at| refill_in(at.parse().unwrap(), now, &tz)),
            [
                "48m (at 18:42 +01:00)",
                "3h05m (at 21:00 +01:00)",
                "1h00m (at 18:55 +01:00)",
                "10h05m (at 04:00 +01:00 tomorrow)",
                "31h (at 01:00 +01:00 on 2026-11-13)",
                "64h (at 10:00 +01:00 on 2026-11-14)",
            ]
        );
    }

    #[test]
    fn dollar_estimates_round_to_two_significant_figures() {
        for (usd, expected) in [
            (0.08, "~$0.08"),
            (1.44, "~$1.40"),
            (3.48, "~$3.50"),
            (12.4, "~$12"),
            (123.0, "~$120"),
            (0.005, "~$0.01"),
            (9.99, "~$10"),
        ] {
            assert_eq!(dollars_estimate(usd).as_deref(), Some(expected), "{usd}");
        }
        for usd in [0.0, 0.0049] {
            assert_eq!(dollars_estimate(usd), None);
        }
    }

    #[test]
    fn compact_count_uses_uppercase_millions() {
        assert_eq!(compact_count(1_200_000), "1M");
        for (value, expected) in [
            (0, "0"),
            (523, "523"),
            (999, "999"),
            (1_000, "1k"),
            (76_500, "76k"),
            (999_999, "999k"),
            (1_000_000, "1M"),
            (999_999_999, "999M"),
        ] {
            assert_eq!(compact_count(value), expected);
        }
    }

    #[test]
    fn compact_count_uses_billions() {
        for (value, expected) in [
            (1_000_000_000, "1B"),
            (2_500_000_000, "2B"),
            (u64::MAX, "18446744073B"),
        ] {
            assert_eq!(compact_count(value), expected);
        }
    }

    #[test]
    fn fmt_bytes_uses_binary_units_and_short_decimals() {
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(1024), "1 KB");
        assert_eq!(fmt_bytes(13_018), "13 KB");
        assert_eq!(fmt_bytes(1_503_238_553), "1.4 GB");
        assert_eq!(fmt_bytes(18 * 1024 * 1024), "18 MB");
    }

    #[test]
    fn fmt_bytes_promotes_values_that_round_to_the_next_tier() {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        const GB: u64 = 1024 * MB;
        const TB: u64 = 1024 * GB;
        let cases: &[(u64, &str)] = &[
            (1_023, "1023 B"),
            (1_024, "1 KB"),
            (1_025, "1.0 KB"),
            (10_188, "9.9 KB"),
            (10_189, "10 KB"),
            (10_199, "10 KB"),
            (10 * KB, "10 KB"),
            (10_445, "10 KB"),
            (1_048_063, "1023 KB"),
            (1_048_064, "1.0 MB"),
            (MB - 1, "1.0 MB"),
            (MB, "1 MB"),
            (MB + 1, "1.0 MB"),
            (10 * MB - 51 * KB, "10 MB"),
            (GB - 1, "1.0 GB"),
            (TB - 1, "1.0 TB"),
            (1024 * TB - 1, "1024 TB"),
        ];
        let actual: Vec<_> = cases.iter().map(|&(n, _)| (n, fmt_bytes(n))).collect();
        let expected: Vec<_> = cases.iter().map(|&(n, s)| (n, s.to_owned())).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn command_preview_bounds_unicode_without_changing_short_commands() {
        assert!(matches!(
            command_preview("echo short"),
            std::borrow::Cow::Borrowed("echo short")
        ));
        let long = format!("start{}end", "é".repeat(130));
        let preview = command_preview(&long);
        assert_eq!(preview.chars().count(), 120);
        assert!(preview.starts_with("start"));
        assert!(preview.ends_with("end"));
        assert!(preview.contains('…'));
    }

    #[test]
    fn money_groups_and_rounds() {
        assert_eq!(dollars2(1_240.567), "$1,240.57");
        assert_eq!(dollars_cap(1_240.0), "$1,240");
    }

    #[test]
    fn dollars_cap_formats_non_whole_amounts_with_cents() {
        assert_eq!(dollars_cap(49.5), "$49.50");
        assert_eq!(dollars_cap(1_240.5), "$1,240.50");
    }

    #[test]
    fn active_duration_covers_each_unit_branch() {
        assert_eq!(active_duration(45), "45s");
        assert_eq!(active_duration(2_460), "41m");
        assert_eq!(active_duration(22_320), "6h12m");
        assert_eq!(active_duration(97_200), "1d03h");
    }

    #[test]
    fn currency_formatters_preserve_symbol_sign_and_sidebar_width() {
        for (currency, amount, expected_full, expected_compact) in [
            ("CNY", 0.0, "¥0.00", "¥0"),
            ("CNY", -0.0, "¥0.00", "¥0"),
            ("CNY", f64::NAN, "¥0.00", "¥0"),
            ("CNY", 0.004, "<¥0.01", "<¥0.01"),
            ("CNY", 0.29, "¥0.29", "¥0.29"),
            ("CNY", 7.0, "¥7.00", "¥7"),
            ("CNY", 9.999, "¥9.99", "¥9.99"),
            ("CNY", 42.99, "¥42.99", "¥42"),
            ("CNY", 2_414.19, "¥2,414.19", "¥2,414"),
            ("CNY", 99_999.99, "¥99,999.99", "¥99,999"),
            ("CNY", 100_000.0, "¥100,000.00", "¥100k"),
            ("CNY", 1_299_999.0, "¥1,299,999.00", "¥1.2M"),
            ("CNY", -0.004, "-¥0.01", "-¥0.01"),
            ("CNY", -0.29, "-¥0.29", "-¥0.29"),
            ("CNY", -1.239, "-¥1.23", "-¥1.23"),
            ("CNY", -1.5, "-¥1.50", "-¥1.50"),
            ("CNY", -9.999, "-¥9.99", "-¥9.99"),
            ("CNY", -42.99, "-¥42.99", "-¥42"),
            ("CNY", -99_999.0, "-¥99,999.00", "-¥99,999"),
            ("USD", 12.34, "$12.34", "$12"),
            ("EUR", 5.5, "EUR 5.50", "EUR 5.50"),
        ] {
            assert_eq!(
                currency2(currency, amount),
                expected_full,
                "{currency} {amount}"
            );
            let compact = currency_left(currency, amount);
            assert_eq!(compact, expected_compact, "{currency} {amount}");
            if matches!(currency, "CNY" | "USD") {
                assert!(
                    unicode_width::UnicodeWidthStr::width(compact.as_str()) <= 8,
                    "{compact:?} exceeds 8 cells"
                );
            }
        }
    }

    #[test]
    fn money_left_floors_at_each_display_tier() {
        for (amount, expected) in [
            (-1.0, "$0"),
            (f64::NAN, "$0"),
            (0.0, "$0"),
            (0.29, "$0.29"),
            (1.13, "$1.13"),
            (7.5, "$7.50"),
            (7.0, "$7"),
            (9.999, "$9.99"),
            (10.0, "$10"),
            (42.99, "$42"),
            (2414.19, "$2,414"),
            (2600.0, "$2,600"),
            (99_999.99, "$99,999"),
            (100_000.0, "$100k"),
            (999_999.0, "$999k"),
            (1_000_000.0, "$1.0M"),
            (1_299_999.0, "$1.2M"),
            (999_900_000.0, "$999.9M"),
        ] {
            let value = dollars_left(amount);
            assert_eq!(value, expected, "{amount}");
            assert!(value.len() <= 8);
        }
    }

    #[test]
    fn expiry_label_floors_to_one_unit() {
        let label = |seconds| expiry_label(jiff::SignedDuration::from_secs(seconds));
        assert_eq!(label(6 * 86_400 + 23 * 3_600), "6d");
        assert_eq!(label(23 * 3_600 + 59 * 60), "23h");
        assert_eq!(label(59 * 60), "59m");
        assert_eq!(label(-60), "0m");
    }

    #[test]
    fn countdown_uses_two_scaled_units() {
        let now: Timestamp = "2026-06-01T12:00:00Z".parse().unwrap();
        assert_eq!(reset_secs(90_000), "1d01h");
        assert_eq!(reset_secs(18_000), "5h00m");
        assert_eq!(
            reset_countdown(now - jiff::SignedDuration::from_secs(1), now),
            "0h00m"
        );
        assert_eq!(
            reset_countdown(now - jiff::SignedDuration::from_secs(10), now),
            "0h00m"
        );
        for (seconds, expected) in [
            (4 * 3_600 + 20 * 60, "4h20m"),
            (45 * 60, "0h45m"),
            (86_400, "1d00h"),
            (6 * 86_400 + 23 * 3_600, "6d23h"),
            (30 * 86_400 + 10 * 3_600, "30d10h"),
        ] {
            assert_eq!(reset_secs(seconds), expected);
        }
        assert_eq!(reset_secs(45 * 60).chars().count(), 5);
        assert_eq!(reset_secs(5 * 86_400).chars().count(), 5);
    }

    #[test]
    fn run_duration_scales_from_one_unit_to_two() {
        for (seconds, expected) in [
            (45, "45s"),
            (18 * 60, "18m"),
            (3_600, "1h00m"),
            (4 * 3_600 + 12 * 60, "4h12m"),
            (26 * 3_600, "1d02h"),
        ] {
            assert_eq!(run_duration(seconds), expected);
        }
    }

    #[test]
    fn duration_uses_largest_exact_unit() {
        assert_eq!(duration_label(0), "0d");
        assert_eq!(duration_label(59), "59m");
        assert_eq!(duration_label(60), "1h");
        assert_eq!(duration_label(1_440), "1d");
    }

    #[test]
    fn local_clock_disambiguates_other_days_in_both_directions() {
        let zone = jiff::tz::TimeZone::system();
        let now = jiff::civil::date(2026, 10, 30)
            .at(12, 56, 0, 0)
            .to_zoned_datetime(zone)
            .unwrap();
        let readings = [-7, -6, -1, 0, 1, 6, 7].map(|days| {
            let at = now.checked_add(jiff::Span::new().days(days)).unwrap();
            local_clock(at.timestamp(), now.timestamp(), now.time_zone())
        });
        assert_eq!(
            readings,
            [
                "2026-10-23 12:56",
                "Sat 12:56",
                "Thu 12:56",
                "12:56",
                "Sat 12:56",
                "Thu 12:56",
                "2026-11-06 12:56",
            ]
        );
    }

    #[test]
    fn local_clock_formats_in_the_given_time_zone() {
        let now: Timestamp = "2026-11-30T01:32:55Z".parse().unwrap();
        let target: Timestamp = "2026-11-30T12:09:00Z".parse().unwrap();
        let plus8 = jiff::tz::TimeZone::fixed(jiff::tz::offset(8));
        let minus5 = jiff::tz::TimeZone::fixed(jiff::tz::offset(-5));
        assert_eq!(
            [
                local_clock(target, now, &plus8),
                local_clock(target, now, &minus5),
            ],
            ["20:09", "Mon 07:09"]
        );
    }

    #[test]
    fn held_start_phrase_has_one_vocabulary_for_all_renderers() {
        let local = jiff::tz::TimeZone::system();
        let since = jiff::civil::date(2026, 6, 1)
            .at(15, 2, 0, 0)
            .to_zoned_datetime(local.clone())
            .unwrap()
            .timestamp();
        let until = since + jiff::SignedDuration::from_hours(6);
        let clock = |at: Timestamp| {
            at.to_zoned_datetime(local.clone())
                .strftime("%H:%M")
                .to_string()
        };
        assert_eq!(
            [
                held_start(since, Some(until), since,),
                held_start(since, None, since,),
            ],
            [
                format!("held 0s, gives up {}", clock(until)),
                "held 0s".to_owned(),
            ]
        );
    }

    #[test]
    fn held_start_disambiguates_a_give_up_on_another_day() {
        let zone = jiff::tz::TimeZone::system();
        let now = jiff::civil::date(2026, 10, 30)
            .at(12, 56, 0, 0)
            .to_zoned_datetime(zone)
            .unwrap();
        let since = now.checked_sub(jiff::Span::new().days(1)).unwrap();
        let until = now.checked_add(jiff::Span::new().days(7)).unwrap();
        assert_eq!(
            held_start(since.timestamp(), Some(until.timestamp()), now.timestamp()),
            "held 1d, gives up 2026-11-06 12:56"
        );
    }

    #[test]
    fn cpu_duration_formats_seconds_minutes_and_hours() {
        for (seconds, expected) in [
            (0, "0s"),
            (5, "5s"),
            (45, "45s"),
            (60, "1m 00s"),
            (125, "2m 05s"),
            (3_599, "59m 59s"),
            (3_600, "1h 00m 00s"),
            (3_725, "1h 02m 05s"),
        ] {
            assert_eq!(cpu_duration(seconds), expected, "{seconds}s");
        }
    }

    #[test]
    fn home_relative_path_normalizes_parents_before_abbreviating_home() {
        assert_eq!(
            home_relative_path_to(
                Some("/home/tester"),
                std::path::Path::new("/home/tester/room/../room-worktrees/old-spike"),
            ),
            "~/room-worktrees/old-spike"
        );
        assert_eq!(
            home_relative_path_to(
                Some("/home/tester"),
                std::path::Path::new("/srv/repo/../worktrees/old-spike"),
            ),
            "/srv/worktrees/old-spike"
        );

        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let real_home = root.join("data/home/tester");
        let spelled_home = root.join("home-tester");
        let outside = root.join("srv/data");
        std::fs::create_dir_all(real_home.join("room-worktrees/old-spike")).unwrap();
        std::fs::create_dir_all(real_home.join("proj/x")).unwrap();
        std::fs::create_dir_all(outside.join("y")).unwrap();
        symlink(&real_home, &spelled_home).unwrap();
        symlink(real_home.join("proj"), root.join("srv/proj-link")).unwrap();
        symlink(&outside, real_home.join("out")).unwrap();
        let home = spelled_home.to_str().unwrap();
        let show = |path: std::path::PathBuf| home_relative_path_to(Some(home), &path);

        assert_eq!(
            [
                show(real_home.join("room-worktrees/old-spike")),
                show(real_home.join("room-worktrees/../room-worktrees/old-spike")),
                show(root.join("srv/proj-link/x")),
                show(spelled_home.join("out/y")),
                show(outside.join("y")),
                show(spelled_home.join("gone/z")),
                show(real_home.join("gone/z")),
            ],
            [
                "~/room-worktrees/old-spike".to_owned(),
                "~/room-worktrees/old-spike".to_owned(),
                "~/proj/x".to_owned(),
                "~/out/y".to_owned(),
                outside.join("y").display().to_string(),
                "~/gone/z".to_owned(),
                real_home.join("gone/z").display().to_string(),
            ],
            "a physical path under a symlinked HOME, a symlinked root into HOME, a spelled path through a symlink out of HOME, a physical path outside HOME, and missing paths"
        );
    }
}
