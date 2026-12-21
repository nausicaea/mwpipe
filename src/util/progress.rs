//! An optional progress bar on stderr (`--progress`). Log lines and reports clear it and write it again below them.

use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Set by `--progress`.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// The bar on the screen now (empty: no bar).
static BAR: Mutex<String> = Mutex::new(String::new());

const WIDTH: usize = 30;
/// The shortest time between two updates of the bar.
const PERIOD: Duration = Duration::from_millis(250);

/// Show progress bars from now on (`--progress`). They show only if stderr is a terminal.
pub fn enable_progress(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// The bar on the screen now, for the logger (empty: no bar).
pub(super) fn current_bar() -> String {
    BAR.lock().map(|bar| bar.clone()).unwrap_or_default()
}

/// Clear the bar, run `f` (it writes a line on stdout), and write the bar again below the line.
pub(super) fn below_bar(f: impl FnOnce()) {
    let bar = BAR.lock();
    let text = bar.as_deref().map(String::as_str).unwrap_or_default();
    if !text.is_empty() {
        let _ = write!(std::io::stderr().lock(), "\r\x1b[K");
    }
    f();
    if !text.is_empty() {
        let mut err = std::io::stderr().lock();
        let _ = write!(err, "{text}");
        let _ = err.flush();
    }
}

/// A progress bar for `total` items. Dropping it removes the bar.
pub struct Progress {
    label: String,
    total: usize,
    start: Instant,
    last: Option<Instant>,
}

impl Progress {
    /// Return a bar, or None if `--progress` is not set or stderr is not a terminal.
    pub fn new(label: &str, total: usize) -> Option<Progress> {
        if !ENABLED.load(Ordering::Relaxed) || !std::io::stderr().is_terminal() || total == 0 {
            return None;
        }
        let mut progress = Progress { label: label.to_string(), total, start: Instant::now(), last: None };
        progress.set(0);
        Some(progress)
    }

    /// Show that `done` items are complete. The bar changes at most four times in a second, and at the end.
    pub fn set(&mut self, done: usize) {
        let now = Instant::now();
        if done < self.total && self.last.is_some_and(|last| now - last < PERIOD) {
            return;
        }
        self.last = Some(now);
        let text = bar_text(&self.label, done, self.total, now - self.start);
        if let Ok(mut bar) = BAR.lock() {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r\x1b[K{text}");
            let _ = err.flush();
            *bar = text;
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Ok(mut bar) = BAR.lock() {
            let _ = write!(std::io::stderr().lock(), "\r\x1b[K");
            bar.clear();
        }
    }
}

/// "voices [#######-------]  120/500  24%  2.0/s  3m 10s left"
fn bar_text(label: &str, done: usize, total: usize, elapsed: Duration) -> String {
    let done = done.min(total);
    let filled = done * WIDTH / total.max(1);
    let percent = done * 100 / total.max(1);
    let rate = done as f64 / elapsed.as_secs_f64().max(0.001);
    let left = if done == 0 || rate <= 0.0 {
        "?".to_string()
    } else {
        duration_text(((total - done) as f64 / rate).round() as u64)
    };
    format!(
        "{label} [{}{}] {done}/{total} {percent}% {rate:.1}/s {left} left",
        "#".repeat(filled),
        "-".repeat(WIDTH - filled)
    )
}

/// "1h 05m", "3m 10s", "42s".
fn duration_text(seconds: u64) -> String {
    match seconds {
        s if s >= 3600 => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
        s if s >= 60 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{s}s"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::start(0, 10, 1, "t [------------------------------] 0/10 0% 0.0/s ? left")]
    #[case::half(5, 10, 10, "t [###############---------------] 5/10 50% 0.5/s 10s left")]
    #[case::end(10, 10, 20, "t [##############################] 10/10 100% 0.5/s 0s left")]
    #[case::hours(1, 10_000, 1, "t [------------------------------] 1/10000 0% 1.0/s 2h 46m left")]
    fn shows_the_progress(#[case] done: usize, #[case] total: usize, #[case] seconds: u64, #[case] expected: &str) {
        assert_eq!(bar_text("t", done, total, Duration::from_secs(seconds)), expected);
    }

    #[rstest]
    #[case::seconds(42, "42s")]
    #[case::minutes(190, "3m 10s")]
    #[case::hours(3900, "1h 05m")]
    fn shows_the_time(#[case] seconds: u64, #[case] expected: &str) {
        assert_eq!(duration_text(seconds), expected);
    }

    #[test]
    fn no_bar_without_the_option() {
        enable_progress(false);
        assert!(Progress::new("t", 10).is_none());
    }
}
