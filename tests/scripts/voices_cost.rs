//! Tests for `scripts/voices-cost.py`.

use std::fs;
use std::process::{Command, Stdio};

use rstest::rstest;

use super::{python, root, stderr};

const ESTIMATE_JSON: &str = r#"{"voices": {"counts": {}, "estimate": {
    "rate": {"model": "m", "servers": ["pod"], "texts": 10, "seconds_per_text": 3.0, "seconds_per_character": 0.02},
    "hours": 12.5, "texts": 3, "characters": 6,
    "sources": [{"source": "Tamriel Rebuilt.esp", "hours": 10.0, "texts": 2, "characters": 4}]}}}"#;

const ESTIMATE_TABLE: &str = "rate: 3.00 s for each text + 2.0 s for each 100 characters (10 texts measured with pod)
source               hours  texts  characters  cost
Tamriel Rebuilt.esp   10.0      2           4  2.20
(all sources)         12.5      3           6  2.75
";

#[rstest]
#[case::price(&["0.22"], ESTIMATE_JSON, 0, ESTIMATE_TABLE)]
#[case::no_estimate(&["0.22"], r#"{"voices": {"counts": {}}}"#, 1, "")]
#[case::no_voices(&["0.22"], "{}", 1, "")]
#[case::not_json(&["0.22"], "I voices: estimate: 1.0 hours", 1, "")]
#[case::not_complete(&["0.22"], r#"{"voices": {"estimate": {"rate": {}}}}"#, 1, "")]
#[case::not_a_number(&["0.2x"], ESTIMATE_JSON, 2, "")]
#[case::no_price(&[], ESTIMATE_JSON, 2, "")]
fn voices_cost_multiplies_the_hours(
    #[case] args: &[&str],
    #[case] json: &str,
    #[case] code: i32,
    #[case] expected: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("voices.json");
    fs::write(&file, json).unwrap();
    let mut args = args.to_vec();
    if !args.is_empty() {
        args.push(file.to_str().unwrap());
    }
    let output = python("scripts/voices-cost.py", &args, &[]);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[test]
fn voices_cost_reads_stdin() {
    let mut child = Command::new("python3")
        .args(["-B", root("scripts/voices-cost.py").to_str().unwrap(), "0.24"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child.stdin.take().unwrap().write_all(ESTIMATE_JSON.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("(all sources)         12.5      3           6  3.00\n"));
}
