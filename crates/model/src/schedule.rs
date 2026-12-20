//! When a queue starts and stops, correct across daylight saving changes (jiff).
//!
//! Local times that don't exist (spring-forward gap) resolve to the later instant;
//! ambiguous ones (fall-back fold) resolve to the earlier instant (jiff "compatible").

use jiff::civil::{Date, Time, Weekday};
use jiff::{SignedDuration, Zoned};
use serde::{Deserialize, Serialize};

/// Which days a start time applies to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Days {
    /// A single date.
    Once(Date),
    /// Every day.
    Daily,
    /// Chosen weekdays (Monday is bit 0, Sunday is bit 6).
    Weekdays(u8),
}

impl Days {
    /// Chosen weekdays from a list.
    pub fn weekdays(days: &[Weekday]) -> Self {
        Days::Weekdays(
            days.iter()
                .fold(0u8, |m, d| m | (1 << d.to_monday_zero_offset())),
        )
    }

    fn matches(&self, d: Date) -> bool {
        match self {
            Days::Once(x) => *x == d,
            Days::Daily => true,
            Days::Weekdays(mask) => mask & (1 << d.weekday().to_monday_zero_offset()) != 0,
        }
    }
}

/// A queue's schedule.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Schedule {
    /// Start time and days (None = only manual starts).
    pub start: Option<(Time, Days)>,
    /// Stop time (applies even without a start time).
    pub stop: Option<Time>,
    /// Synchronization queues: re-check every interval until the stop time, or until
    /// the end of the day without one.
    pub sync_every: Option<SignedDuration>,
}

impl Schedule {
    /// True when anything is set. An empty schedule is stored as none.
    pub fn is_set(&self) -> bool {
        *self != Self::default()
    }

    /// The next scheduled start strictly after `now`, in `now`'s time zone.
    pub fn next_start(&self, now: &Zoned) -> Option<Zoned> {
        let (time, days) = self.start.as_ref()?;
        let today = now.date();
        if let Days::Once(d) = days {
            let z = d
                .to_datetime(*time)
                .to_zoned(now.time_zone().clone())
                .ok()?;
            return (z > *now).then_some(z);
        }
        // Weekday masks repeat weekly; 8 days covers "today, but the time has passed".
        let mut d = today;
        for _ in 0..8 {
            if days.matches(d)
                && let Ok(z) = d.to_datetime(*time).to_zoned(now.time_zone().clone())
                && z > *now
            {
                return Some(z);
            }
            d = d.tomorrow().ok()?;
        }
        None
    }

    /// When a run that started at `started` must stop: the first occurrence of the
    /// stop time after the start (the same day or the next).
    pub fn stop_after(&self, started: &Zoned) -> Option<Zoned> {
        let stop = self.stop?;
        let tz = started.time_zone().clone();
        let same = started.date().to_datetime(stop).to_zoned(tz.clone()).ok()?;
        if same > *started {
            return Some(same);
        }
        started
            .date()
            .tomorrow()
            .ok()?
            .to_datetime(stop)
            .to_zoned(tz)
            .ok()
    }

    /// Next synchronization check after the previous one, or None when the window
    /// (stop time, else end of the day the run started) is over.
    pub fn next_sync(&self, last: &Zoned, run_started: &Zoned) -> Option<Zoned> {
        let every = self.sync_every?;
        if every <= SignedDuration::ZERO {
            return None;
        }
        let next = last.checked_add(every).ok()?;
        let end = match self.stop_after(run_started) {
            Some(s) => s,
            None => run_started
                .date()
                .tomorrow()
                .ok()?
                .to_zoned(run_started.time_zone().clone())
                .ok()?,
        };
        (next < end).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::{date, time};
    use jiff::tz::TimeZone;

    fn berlin(y: i16, m: i8, d: i8, h: i8, min: i8) -> Zoned {
        date(y, m, d)
            .at(h, min, 0, 0)
            .to_zoned(TimeZone::get("Europe/Berlin").unwrap())
            .unwrap()
    }

    #[test]
    fn daily_start_later_today_or_tomorrow() {
        let s = Schedule {
            start: Some((time(22, 0, 0, 0), Days::Daily)),
            ..Default::default()
        };
        assert_eq!(
            s.next_start(&berlin(2026, 6, 1, 21, 0)),
            Some(berlin(2026, 6, 1, 22, 0))
        );
        assert_eq!(
            s.next_start(&berlin(2026, 6, 1, 22, 0)),
            Some(berlin(2026, 6, 2, 22, 0))
        );
    }

    #[test]
    fn weekdays_only() {
        // 2026-06-05 is a Friday.
        let s = Schedule {
            start: Some((
                time(9, 0, 0, 0),
                Days::weekdays(&[Weekday::Monday, Weekday::Wednesday]),
            )),
            ..Default::default()
        };
        assert_eq!(
            s.next_start(&berlin(2026, 6, 5, 12, 0)),
            Some(berlin(2026, 6, 8, 9, 0))
        );
        assert_eq!(
            s.next_start(&berlin(2026, 6, 8, 8, 59)),
            Some(berlin(2026, 6, 8, 9, 0))
        );
        assert_eq!(
            s.next_start(&berlin(2026, 6, 8, 9, 1)),
            Some(berlin(2026, 6, 10, 9, 0))
        );
    }

    #[test]
    fn once_in_the_past_never_fires() {
        let s = Schedule {
            start: Some((time(9, 0, 0, 0), Days::Once(date(2026, 6, 1)))),
            ..Default::default()
        };
        assert_eq!(
            s.next_start(&berlin(2026, 5, 31, 23, 0)),
            Some(berlin(2026, 6, 1, 9, 0))
        );
        assert_eq!(s.next_start(&berlin(2026, 6, 1, 9, 30)), None);
    }

    #[test]
    fn dst_gap_and_fold() {
        // 2026-03-29: 02:00-03:00 doesn't exist in Berlin, so the later instant (03:30 CEST).
        let s = Schedule {
            start: Some((time(2, 30, 0, 0), Days::Daily)),
            ..Default::default()
        };
        let z = s.next_start(&berlin(2026, 3, 29, 0, 0)).unwrap();
        assert_eq!((z.hour(), z.minute()), (3, 30));
        // 2026-10-25: 02:30 happens twice, so the earlier one (still CEST, +02:00).
        let z = s.next_start(&berlin(2026, 10, 25, 0, 0)).unwrap();
        assert_eq!(z.offset().seconds(), 2 * 3600);
        // Mar 29 01:00 CET to Mar 30 01:00 CEST is 23 h (the clocks jump at 02:00 on the 29th).
        let s = Schedule {
            start: Some((time(1, 0, 0, 0), Days::Daily)),
            ..Default::default()
        };
        let a = s.next_start(&berlin(2026, 3, 29, 0, 0)).unwrap();
        let b = s.next_start(&a).unwrap();
        assert_eq!(
            b.timestamp().duration_since(a.timestamp()),
            SignedDuration::from_hours(23)
        );
    }

    #[test]
    fn stop_same_day_or_next() {
        let s = Schedule {
            stop: Some(time(6, 0, 0, 0)),
            ..Default::default()
        };
        assert_eq!(
            s.stop_after(&berlin(2026, 6, 1, 23, 0)),
            Some(berlin(2026, 6, 2, 6, 0))
        );
        assert_eq!(
            s.stop_after(&berlin(2026, 6, 1, 1, 0)),
            Some(berlin(2026, 6, 1, 6, 0))
        );
    }

    #[test]
    fn sync_until_stop_or_end_of_day() {
        let mut s = Schedule {
            sync_every: Some(SignedDuration::from_mins(30)),
            ..Default::default()
        };
        let start = berlin(2026, 6, 1, 23, 0);
        let n1 = s.next_sync(&start, &start).unwrap();
        assert_eq!(n1, berlin(2026, 6, 1, 23, 30));
        assert_eq!(s.next_sync(&n1, &start), None, "midnight ends the day");
        s.stop = Some(time(1, 0, 0, 0));
        let n2 = s.next_sync(&n1, &start).unwrap();
        assert_eq!(n2, berlin(2026, 6, 2, 0, 0));
        assert_eq!(s.next_sync(&berlin(2026, 6, 2, 0, 30), &start), None);
    }

    #[test]
    fn serde_roundtrip() {
        let s = Schedule {
            start: Some((time(9, 0, 0, 0), Days::weekdays(&[Weekday::Saturday]))),
            stop: Some(time(17, 0, 0, 0)),
            sync_every: Some(SignedDuration::from_mins(15)),
        };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Schedule>(&j).unwrap(), s);
        // The catalog stores this text, so it must not change.
        let mut s = s;
        s.start = Some((time(9, 0, 0, 0), Days::Weekdays(32)));
        assert_eq!(
            serde_json::to_string(&s).unwrap(),
            r#"{"start":["09:00:00",{"weekdays":32}],"stop":"17:00:00","sync_every":"PT15M"}"#
        );
        let once: Schedule = serde_json::from_str(
            r#"{"start":["09:30:00",{"once":"2026-11-14"}],"stop":null,"sync_every":null}"#,
        )
        .unwrap();
        assert_eq!(
            once.start,
            Some((time(9, 30, 0, 0), Days::Once(date(2026, 11, 14))))
        );
        let daily: Schedule =
            serde_json::from_str(r#"{"start":["09:30:00","daily"],"stop":null,"sync_every":null}"#)
                .unwrap();
        assert_eq!(daily.start.unwrap().1, Days::Daily);
    }
}
