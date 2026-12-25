//! The reports of mwpipe (ADR-0020): tables of text on stdout, or one JSON object on stdout at the end of the
//! command (`--json`). The log, the warnings and the progress bar stay on stderr.
//!
//! `main` makes one `Reports` for the command. It gives `&mut Reports` to the steps that write reports (for example
//! `Pipeline::run`, `Workspace::voices`), and at the end it calls `finish`.

use std::io::Write;

use serde::Serialize;
use serde_json::{Map, Value};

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

/// The reports of one command: tables on the output, or (`--json`) one JSON object at the end.
pub struct Reports {
    json: bool,
    /// `--show-modifications`: also report each line whose text a mod changed.
    modifications: bool,
    /// The reports of the command, for `--json`.
    values: Map<String, Value>,
    /// Where the reports go: stdout, or a buffer in the tests.
    output: Box<dyn Write>,
}

impl Reports {
    /// Reports to `output`. `json`: one JSON object at the end (`finish`), and no tables.
    pub fn new(json: bool, output: Box<dyn Write>) -> Reports {
        Reports { json, modifications: false, values: Map::new(), output }
    }

    /// The same reports, and with `modifications` (`--show-modifications`) also each line whose text a mod changed.
    pub fn with_modifications(mut self, modifications: bool) -> Reports {
        self.modifications = modifications;
        self
    }

    /// Return true if the reports give each line whose text a mod changed (`--show-modifications`).
    pub fn modifications(&self) -> bool {
        self.modifications
    }

    /// Reports to stdout (`--json`: `json`).
    pub fn stdout(json: bool) -> Reports {
        Reports::new(json, Box::new(Stdout))
    }

    /// Write a report. `key` is the field of the report in the JSON object; a dot makes an object in an object
    /// ("voices.estimate"). `title` goes to the log, and before the text on the output. `text` makes the text of
    /// the report (only without `--json`).
    pub fn write(&mut self, key: &str, title: &str, value: &impl Serialize, text: impl FnOnce() -> String) {
        log::info!("{title}");
        if self.json {
            let value = serde_json::to_value(value).unwrap_or(Value::Null);
            insert(&mut self.values, key, value);
        } else {
            self.out(&super::printable(&format!("{title}\n{}\n", text())));
        }
    }

    /// With `--json`: write the reports of the command as one JSON object.
    pub fn finish(mut self) {
        if self.json {
            let values = std::mem::take(&mut self.values);
            let text = serde_json::to_string_pretty(&Value::Object(values)).unwrap_or_default();
            self.out(&format!("{text}\n"));
        }
    }

    fn out(&mut self, text: &str) {
        let _ = self.output.write_all(text.as_bytes()).and_then(|()| self.output.flush());
    }
}

impl Default for Reports {
    /// Tables on stdout.
    fn default() -> Reports {
        Reports::stdout(false)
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

/// Stdout. Each write first clears the progress bar, and then writes it again below the text.
struct Stdout;

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut result = Ok(0);
        super::progress::below_bar(|| {
            let mut stdout = std::io::stdout().lock();
            result = stdout.write_all(buf).and_then(|()| stdout.flush()).map(|()| buf.len());
        });
        result
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::reports;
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
    fn a_report_goes_to_the_output_and_only_its_title_to_the_log() {
        let mut table = Table::new(&[("name", Align::Left)]);
        table.row(["row"]);
        let (mut reports, out) = reports(false);
        let logs = capture_logs(|| reports.write("a", "t: title", &1, || table.render())).1;
        reports.finish();
        assert_eq!(out.text(), "t: title\nname\nrow\n\n");
        assert_eq!(logs.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(), ["I t: title"]);
    }

    #[test]
    fn a_report_has_no_control_characters() {
        let (mut reports, out) = reports(false);
        reports.write("a", "t", &1, || "Mod\x1b[2J\n".to_string());
        assert_eq!(out.text(), "t\nMod\\u{1b}[2J\n\n");
    }

    #[test]
    fn json_writes_one_object_at_the_end() {
        let (mut reports, out) = reports(true);
        reports.write("voices.lines", "t", &serde_json::json!({"lines": 2}), || unreachable!());
        reports.write("voices.files", "t", &3, String::new);
        reports.write("textures", "t", &[1], String::new);
        assert_eq!(out.text(), "", "no output before the end");
        reports.finish();
        let value: Value = serde_json::from_str(&out.text()).unwrap();
        assert_eq!(value, serde_json::json!({"voices": {"lines": {"lines": 2}, "files": 3}, "textures": [1]}));
    }
}
