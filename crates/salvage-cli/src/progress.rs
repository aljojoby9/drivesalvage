use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

/// Single-line status on stderr: rewritten in place on a terminal, throttled lines otherwise
/// (so logs from automation stay readable).
pub struct StatusLine {
    tty: bool,
    interval: Duration,
    last: Option<Instant>,
    last_len: usize,
}

impl StatusLine {
    pub fn new() -> Self {
        let tty = std::io::stderr().is_terminal();
        let interval = if tty {
            Duration::from_millis(250)
        } else {
            Duration::from_secs(5)
        };
        Self {
            tty,
            interval,
            last: None,
            last_len: 0,
        }
    }

    pub fn update(&mut self, text: &str) {
        let due = self.last.is_none_or(|t| t.elapsed() >= self.interval);
        if !due {
            return;
        }
        self.last = Some(Instant::now());
        let mut err = std::io::stderr().lock();
        // Write failures on stderr (closed pipe) must not abort a recovery.
        if self.tty {
            let pad = self.last_len.saturating_sub(text.chars().count());
            let _ = write!(err, "\r{text}{}", " ".repeat(pad));
            let _ = err.flush();
            self.last_len = text.chars().count();
        } else {
            let _ = writeln!(err, "{text}");
        }
    }

    /// Ends the in-place line so following output starts on a fresh row.
    pub fn finish(&mut self) {
        if self.tty && self.last_len > 0 {
            eprintln!();
            self.last_len = 0;
        }
        self.last = None;
    }
}
