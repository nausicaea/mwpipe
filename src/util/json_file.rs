//! JSON files of the state and cache directories, and the JSON text of the spec hash.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{Context, Error, Result};

/// Read a JSON file. Return None if the file does not exist.
pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| Error::new(format!("{}: invalid JSON: {err}", path.display()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).ctx(path),
    }
}

/// Read a JSON file. Return the default value if the file does not exist.
pub fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(load_json(path)?.unwrap_or_default())
}

/// Write a JSON file atomically, with sorted keys and an indent of 2.
pub fn save_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ctx(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    // through Value: its objects sort their keys
    let value = serde_json::to_value(data)?;
    let text = serde_json::to_string_pretty(&value)?;
    fs::write(&tmp, text).ctx(&tmp)?;
    fs::rename(&tmp, path).ctx(path)
}

/// JSON text with the format of Python's `json.dumps(value, sort_keys=True)`.
/// The install manifest stores hashes of this text, so it must stay the same as in older versions.
pub fn py_json(value: &Value) -> String {
    let mut out = String::new();
    write_py_json(value, &mut out);
    out
}

fn write_py_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{08}' => out.push_str("\\b"),
                    '\u{0c}' => out.push_str("\\f"),
                    c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                        let mut units = [0u16; 2];
                        for unit in c.encode_utf16(&mut units) {
                            let _ = write!(out, "\\u{unit:04x}");
                        }
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json(&Value::String(key.clone()), out);
                out.push_str(": ");
                write_py_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn python_json_format() {
        let value = json!({"md5": "x", "choices": null, "data": ["a", "é"], "hashes": [{"path": "a\\b"}]});
        assert_eq!(
            py_json(&value),
            r#"{"choices": null, "data": ["a", "\u00e9"], "hashes": [{"path": "a\\b"}], "md5": "x"}"#
        );
    }
}
