//! The log lines of mwpipe, and their capture in the tests.

use std::io::Write;

#[cfg(test)]
thread_local! {
    /// Set by tests: the log lines of this thread go here, and not to stderr.
    static CAPTURE: std::cell::RefCell<Option<Vec<(log::Level, String)>>> = const { std::cell::RefCell::new(None) };
}

/// Write the log lines of mwpipe as "I message" to stderr. `-v` adds the debug lines.
pub fn init_logging(verbose: bool) {
    // The logger lets each mwpipe line through; the max level of `log` selects the lines.
    let _ = env_logger::Builder::new()
        .filter_level(log::LevelFilter::Off)
        .filter_module("mwpipe", log::LevelFilter::Debug)
        .format(|buf, record| {
            let message = record.args().to_string();
            let line = format!("{} {}", &record.level().as_str()[..1], super::printable(&message));
            #[cfg(test)]
            if capture(record.level(), &line) {
                return Ok(());
            }
            let bar = super::progress::current_bar();
            if bar.is_empty() {
                writeln!(buf, "{line}")
            } else {
                // clear the progress bar, write the line, and write the bar again below it
                write!(buf, "\r\x1b[K{line}\n{bar}")
            }
        })
        .try_init(); // Err: a logger is already set (a test or a second call)
    log::set_max_level(if verbose { log::LevelFilter::Debug } else { log::LevelFilter::Info });
}

/// Keep the line if this thread captures its log lines.
#[cfg(test)]
fn capture(level: log::Level, line: &str) -> bool {
    CAPTURE.with(|cap| cap.borrow_mut().as_mut().map(|lines| lines.push((level, line.to_string())))).is_some()
}

/// Run `f` and return its result with the log lines that it wrote on this thread (tests only).
#[cfg(test)]
pub fn capture_logs<R>(f: impl FnOnce() -> R) -> (R, Vec<(log::Level, String)>) {
    init_logging(true);
    CAPTURE.with(|cap| *cap.borrow_mut() = Some(Vec::new()));
    let result = f();
    let lines = CAPTURE.with(|cap| cap.borrow_mut().take()).unwrap_or_default();
    (result, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_line_has_no_control_characters() {
        let ((), logs) = capture_logs(|| log::warn!("- Mod\x1b[2J: {}", "a\nb"));
        assert_eq!(logs, [(log::Level::Warn, "W - Mod\\u{1b}[2J: a\nb".to_string())]);
    }
}
