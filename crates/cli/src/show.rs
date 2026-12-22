//! Text for the terminal: sizes, times and the progress line.

use std::io::Write;
use std::time::Duration;

use ldm_ipc::api::{Phase, ProgressView, Span};
use ldm_model::num;

/// `println!` that ends the process quietly when stdout is closed
/// (`ldm-cli ... | head`) instead of panicking.
macro_rules! out {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        if let Err(e) = writeln!(std::io::stdout().lock(), $($t)*)
            && e.kind() == std::io::ErrorKind::BrokenPipe
        {
            std::process::exit(0);
        }
    }};
}
pub(crate) use out;

/// Bytes in binary units: "1.5 KiB".
pub fn human(b: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// "m:ss", or "h:mm:ss" from an hour on.
pub fn eta(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// A small text map of the file: '#' received, '-' still to come.
pub fn bar(spans: &[Span], total: Option<u64>, width: usize) -> String {
    let Some(total) = total.filter(|t| *t > 0) else {
        return String::new();
    };
    let cell = |b: u64| {
        num::f64_to_usize(((b as f64) / (total as f64) * (width as f64)).round()).min(width)
    };
    let mut cells = vec!['-'; width];
    for s in spans {
        for c in cells.iter_mut().take(cell(s.cursor)).skip(cell(s.start)) {
            *c = '#';
        }
    }
    format!("[{}]", cells.into_iter().collect::<String>())
}

/// One line about a running download.
pub fn progress_line(p: &ProgressView) -> String {
    match p.phase {
        Phase::Waiting => "waiting for a free slot".to_string(),
        Phase::Probing => "connecting".to_string(),
        Phase::Finalizing => "checking and moving into place".to_string(),
        Phase::Retrying => format!("retrying (attempt {})", p.attempt),
        Phase::WaitingForSpace => "waiting for free disk space".to_string(),
        _ => {
            let pct = p
                .total
                .filter(|t| *t > 0)
                .map(|t| (p.received as f64) * 100.0 / (t as f64));
            format!(
                "{} {}/{}  {}/s  ETA {}  conns {}  {}",
                pct.map_or("   ?  ".to_string(), |p| format!("{p:5.1}%")),
                human(p.received),
                p.total.map_or("?".to_string(), human),
                human(num::f64_to_u64(p.speed)),
                p.eta_secs
                    .map_or("--".to_string(), |s| eta(Duration::from_secs(s))),
                p.live,
                bar(&p.spans, p.total, 30),
            )
        }
    }
}

/// Rewrites the progress line on stderr, at most twice a second.
#[derive(Debug)]
pub struct Ticker {
    on: bool,
    last: Option<std::time::Instant>,
    drawn: bool,
}

impl Ticker {
    pub fn new(on: bool) -> Self {
        Self {
            on,
            last: None,
            drawn: false,
        }
    }

    pub fn draw(&mut self, p: &ProgressView) {
        let due = self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500));
        if !self.on || !due {
            return;
        }
        self.last = Some(std::time::Instant::now());
        self.drawn = true;
        let mut err = std::io::stderr();
        let _ = write!(err, "\r\x1b[2K{}", progress_line(p));
        let _ = err.flush();
    }

    /// Clear the line before other output.
    pub fn clear(&mut self) {
        if std::mem::take(&mut self.drawn) {
            eprint!("\r\x1b[2K");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times() {
        assert_eq!(human(10), "10 B");
        assert_eq!(human(1536), "1.5 KiB");
        assert_eq!(human(5 << 30), "5.0 GiB");
        assert_eq!(eta(Duration::from_secs(75)), "1:15");
        assert_eq!(eta(Duration::from_secs(3725)), "1:02:05");
    }

    #[test]
    fn the_bar_marks_received_parts() {
        let span = |start, end, cursor| Span {
            start,
            end,
            cursor,
            durable: cursor,
            live: 1,
        };
        let b = bar(&[span(0, 50, 50), span(50, 100, 70)], Some(100), 10);
        assert_eq!(b, "[#######---]");
        assert_eq!(bar(&[], None, 10), "");
    }
}
