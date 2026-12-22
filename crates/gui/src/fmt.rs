//! Human-readable sizes, speeds, durations and dates.

use ldm_model::num;

/// Decimal units (MB = 10^6), as file managers on Linux/macOS and our quota use.
pub fn size(b: u64) -> String {
    const U: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    if b < 1000 {
        return format!("{b} B");
    }
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else if v >= 10.0 {
        format!("{v:.1} {}", U[i])
    } else {
        format!("{v:.2} {}", U[i])
    }
}

/// Like [`size`] but always with two decimals (a live counter that visibly moves).
pub fn size_precise(b: u64) -> String {
    const U: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
    if b < 1000 {
        return format!("{b} B");
    }
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    format!("{v:.2} {}", U[i])
}

/// "12 s", "1 min 05 s", "2 h 03 min", "3 days 4 h".
pub fn eta_words(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d} {} {h} h", if d == 1 { "day" } else { "days" })
    } else if h > 0 {
        format!("{h} h {m:02} min")
    } else if m > 0 {
        format!("{m} min {s:02} s")
    } else {
        format!("{s} s")
    }
}

pub fn speed(bps: f64) -> String {
    if !bps.is_finite() || bps < 1.0 {
        return String::new();
    }
    format!("{}/s", size(num::f64_to_u64(bps)))
}

/// `0:42`, `12:05`, `1:02:03`, `3 d 4 h`.
pub fn eta(secs: u64) -> String {
    let (d, h, m, s) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60, secs % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn percent(done: u64, total: Option<u64>) -> Option<f32> {
    let t = total.filter(|t| *t > 0)?;
    Some(num::f64_to_f32(done.min(t) as f64 / t as f64 * 100.0))
}

/// "Today 14:02", "Yesterday 09:10", "Mon 08:00" (within a week), else "2026-11-02".
pub fn relative_date(unix: i64, now: &jiff::Zoned) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(unix) else {
        return String::new();
    };
    let t = ts.to_zoned(now.time_zone().clone());
    // Date minus date is a span in whole days.
    let days = (now.date() - t.date()).get_days();
    let hm = t.strftime("%H:%M");
    if days == 0 {
        format!("Today {hm}")
    } else if days == 1 {
        format!("Yesterday {hm}")
    } else if (2..7).contains(&days) {
        format!("{} {hm}", t.strftime("%a"))
    } else {
        t.strftime("%Y-%m-%d").to_string()
    }
}

/// A coming time: "today at 23:30", "tomorrow at 02:00", "on Sat at 09:00" (within a
/// week), else "on 2026-12-24 at 09:00".
pub fn future_date(unix: i64, now: &jiff::Zoned) -> String {
    let Ok(ts) = jiff::Timestamp::from_second(unix) else {
        return String::new();
    };
    let t = ts.to_zoned(now.time_zone().clone());
    let days = (t.date() - now.date()).get_days();
    let hm = t.strftime("%H:%M");
    match days {
        0 => format!("today at {hm}"),
        1 => format!("tomorrow at {hm}"),
        2..=6 => format!("on {} at {hm}", t.strftime("%a")),
        _ => format!("on {} at {hm}", t.strftime("%Y-%m-%d")),
    }
}

pub fn full_date(unix: i64, now: &jiff::Zoned) -> String {
    jiff::Timestamp::from_second(unix)
        .map(|ts| {
            ts.to_zoned(now.time_zone().clone())
                .strftime("%Y-%m-%d %H:%M:%S %Z")
                .to_string()
        })
        .unwrap_or_default()
}

/// Choices for "when done" lists, in display order (`None` = do nothing).
pub const WHEN_DONE_CHOICES: [(Option<ldm_ipc::api::WhenDone>, &str); 6] = {
    use ldm_ipc::api::WhenDone as W;
    [
        (None, "Do nothing"),
        (Some(W::Exit), "Quit LDM"),
        (Some(W::Sleep), "Sleep"),
        (Some(W::Hibernate), "Hibernate"),
        (Some(W::Shutdown), "Shut down"),
        (Some(W::ForceShutdown), "Shut down, even if programs object"),
    ]
};

/// `s` cut to at most `max` characters, with "…" in the middle (keeps the
/// extension of a file name visible).
pub fn middle_ellipsis(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max || max < 5 {
        return s.to_string();
    }
    let tail = (max - 1) / 2;
    let head = max - 1 - tail;
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(n - tail).collect();
    format!("{start}…{end}")
}

/// "Shut down", "Sleep" and so on (title case, for buttons and labels).
pub fn when_done(a: ldm_ipc::api::WhenDone) -> &'static str {
    use ldm_ipc::api::WhenDone as W;
    match a {
        W::Exit => "Quit LDM",
        W::Sleep => "Sleep",
        W::Hibernate => "Hibernate",
        W::Shutdown | W::ForceShutdown => "Shut down",
    }
}

/// "The computer shuts down in" (followed by the time left).
pub fn countdown_lead(a: ldm_ipc::api::WhenDone) -> &'static str {
    use ldm_ipc::api::WhenDone as W;
    match a {
        W::Exit => "LDM quits in",
        W::Sleep => "The computer goes to sleep in",
        W::Hibernate => "The computer hibernates in",
        W::Shutdown | W::ForceShutdown => "The computer shuts down in",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn middle_ellipsis_keeps_both_ends() {
        assert_eq!(middle_ellipsis("short.zip", 32), "short.zip");
        let m = middle_ellipsis("dataset-weather-2025.parquet.zip", 16);
        assert_eq!(m.chars().count(), 16);
        assert!(m.starts_with("dataset") && m.ends_with("t.zip") && m.contains('…'));
    }

    #[test]
    fn sizes() {
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1_000), "1.00 kB");
        assert_eq!(size(5_900_000_000), "5.90 GB");
        assert_eq!(size(812_000_000), "812 MB");
        assert_eq!(size(41_200_000), "41.2 MB");
    }

    #[test]
    fn etas() {
        assert_eq!(eta(42), "0:42");
        assert_eq!(eta(725), "12:05");
        assert_eq!(eta(3723), "1:02:03");
        assert_eq!(eta(3 * 86_400 + 4 * 3600), "3 d 4 h");
        assert_eq!(eta_words(42), "42 s");
        assert_eq!(eta_words(65), "1 min 05 s");
        assert_eq!(eta_words(7380), "2 h 03 min");
        assert_eq!(size_precise(67_041_000), "67.04 MB");
    }

    #[test]
    fn dates() {
        let tz = jiff::tz::TimeZone::UTC;
        let now = jiff::Timestamp::from_second(1_763_000_000)
            .unwrap()
            .to_zoned(tz);
        let n = now.timestamp().as_second();
        assert!(relative_date(n - 60, &now).starts_with("Today "));
        assert!(relative_date(n - 86_400, &now).starts_with("Yesterday "));
        assert_eq!(relative_date(n - 40 * 86_400, &now).len(), 10);
        assert!(future_date(n + 86_400, &now).starts_with("tomorrow at "));
        assert!(future_date(n + 3 * 86_400, &now).starts_with("on "));
    }

    #[test]
    fn percents() {
        assert_eq!(percent(50, Some(200)), Some(25.0));
        assert_eq!(percent(5, None), None);
        assert_eq!(percent(500, Some(200)), Some(100.0));
    }
}
