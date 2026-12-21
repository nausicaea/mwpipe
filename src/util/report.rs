//! The reports of mwpipe (ADR-0020): tables of text on stdout, or one JSON object on stdout at the end of the
//! command (`--json`). The log, the warnings and the progress bar stay on stderr.
//!
//! The steps write their reports from the main thread. Thus the state of the reports is a thread-local value.

use std::cell::{Cell, RefCell};
use std::io::Write;

use serde::Serialize;
use serde_json::{Map, Value};

thread_local! {
    /// Set by `--json`.
    static JSON: Cell<bool> = const { Cell::new(false) };
    /// The reports of the command, for `--json`.
    static REPORTS: RefCell<Map<String, Value>> = RefCell::new(Map::new());
    /// Set by tests: the lines on stdout of this thread go here.
    #[cfg(test)]
    static CAPTURE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Write the reports as one JSON object at the end of the command (`--json`), and not as tables.
pub fn enable_json(on: bool) {
    JSON.with(|json| json.set(on));
}

/// The alignment of a column: text on the left, numbers on the right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
}

/// A table of text. Each column has the width of its longest value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    columns: Vec<(String, Align)>,
    rows: Vec<Vec<String>>,
}

impl Table {
    /// A table with these column names.
    pub fn new(columns: &[(&str, Align)]) -> Table {
        Table { columns: columns.iter().map(|(name, align)| ((*name).to_string(), *align)).collect(), rows: Vec::new() }
    }

    /// Add a row. A missing cell is empty.
    pub fn row(&mut self, cells: impl IntoIterator<Item = impl ToString>) -> &mut Table {
        self.rows.push(cells.into_iter().map(|c| c.to_string()).collect());
        self
    }

    /// The text of the table: the column names, then the rows. Two spaces between the columns, and no spaces at
    /// the end of a line.
    pub fn render(&self) -> String {
        let width = |cell: &str| cell.chars().count();
        let names: Vec<&str> = self.columns.iter().map(|(name, _)| name.as_str()).collect();
        let lines: Vec<Vec<&str>> = std::iter::once(names)
            .chain(self.rows.iter().map(|row| row.iter().map(String::as_str).collect()))
            .collect();
        let widths: Vec<usize> = (0..self.columns.len())
            .map(|i| lines.iter().map(|line| line.get(i).map_or(0, |c| width(c))).max().unwrap_or(0))
            .collect();
        let mut text = String::new();
        for line in &lines {
            let cells: Vec<String> = self
                .columns
                .iter()
                .enumerate()
                .map(|(i, (_, align))| {
                    let cell = line.get(i).copied().unwrap_or("");
                    let pad = " ".repeat(widths[i] - width(cell));
                    match align {
                        Align::Left => format!("{cell}{pad}"),
                        Align::Right => format!("{pad}{cell}"),
                    }
                })
                .collect();
            text.push_str(cells.join("  ").trim_end());
            text.push('\n');
        }
        text
    }
}

/// Write a report. `key` is the field of the report in the JSON object; a dot makes an object in an object
/// ("voices.estimate"). `title` goes to the log, and before the text on stdout. `text` makes the text of the report
/// (only without `--json`).
pub fn write_report(key: &str, title: &str, value: &impl Serialize, text: impl FnOnce() -> String) {
    log::info!("{title}");
    if JSON.with(Cell::get) {
        let value = serde_json::to_value(value).unwrap_or(Value::Null);
        REPORTS.with(|reports| insert(&mut reports.borrow_mut(), key, value));
    } else {
        out(&format!("{title}\n{}\n", text()));
    }
}

/// Put `value` at the path `key` (parts with a dot between them).
fn insert(map: &mut Map<String, Value>, key: &str, value: Value) {
    match key.split_once('.') {
        Some((first, rest)) => {
            let entry = map.entry(first).or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            if let Value::Object(inner) = entry {
                insert(inner, rest, value);
            }
        }
        None => {
            map.insert(key.to_string(), value);
        }
    }
}

/// With `--json`: write the reports of the command as one JSON object on stdout.
pub fn finish_reports() {
    if JSON.with(Cell::get) {
        let reports = REPORTS.with(|reports| std::mem::take(&mut *reports.borrow_mut()));
        let text = serde_json::to_string_pretty(&Value::Object(reports)).unwrap_or_default();
        out(&format!("{text}\n"));
    }
}

/// Write text on stdout. First clear the progress bar, and then write it again below the text.
fn out(text: &str) {
    #[cfg(test)]
    if CAPTURE.with(|cap| cap.borrow_mut().as_mut().map(|out| out.push_str(text))).is_some() {
        return;
    }
    super::progress::below_bar(|| {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    });
}

/// Run `f` and return its result with the text that it wrote on stdout on this thread (tests only). `json`:
/// as `--json`, and the text includes the JSON object at the end.
#[cfg(test)]
pub fn capture_output<R>(json: bool, f: impl FnOnce() -> R) -> (R, String) {
    enable_json(json);
    REPORTS.with(|reports| reports.borrow_mut().clear());
    CAPTURE.with(|cap| *cap.borrow_mut() = Some(String::new()));
    let result = f();
    finish_reports();
    enable_json(false);
    let text = CAPTURE.with(|cap| cap.borrow_mut().take()).unwrap_or_default();
    (result, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::capture_logs;
    use rstest::rstest;

    #[rstest]
    #[case::short(&[("a", "1")], "name  n\na     1\n")]
    #[case::long_name(&[("Tamriel_Data.esm", "12"), ("b", "3456")], "name                 n\nTamriel_Data.esm    12\nb                 3456\n")]
    #[case::unicode(&[("Ä", "1")], "name  n\nÄ     1\n")]
    #[case::wide_number(&[("a", "1234567")], "name        n\na     1234567\n")]
    fn the_columns_have_the_width_of_the_longest_value(#[case] rows: &[(&str, &str)], #[case] expected: &str) {
        let mut table = Table::new(&[("name", Align::Left), ("n", Align::Right)]);
        for (name, n) in rows {
            table.row([*name, *n]);
        }
        assert_eq!(table.render(), expected);
    }

    #[test]
    fn a_report_goes_to_stdout_and_only_its_title_to_the_log() {
        let mut table = Table::new(&[("name", Align::Left)]);
        table.row(["row"]);
        let ((_, out), logs) =
            capture_logs(|| capture_output(false, || write_report("a", "t: title", &1, || table.render())));
        assert_eq!(out, "t: title\nname\nrow\n\n");
        assert_eq!(logs.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(), ["I t: title"]);
    }

    #[test]
    fn json_writes_one_object_at_the_end() {
        let (_, out) = capture_output(true, || {
            write_report("voices.lines", "t", &serde_json::json!({"lines": 2}), || unreachable!());
            write_report("voices.files", "t", &3, String::new);
            write_report("textures", "t", &[1], String::new);
        });
        let value: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value, serde_json::json!({"voices": {"lines": {"lines": 2}, "files": 3}, "textures": [1]}));
    }
}
