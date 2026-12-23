//! JSON files of the state and cache directories.

use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{Context, Error, Result, write_atomic};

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

/// Replace each text in a JSON value, also in its tables and lists. The keys and the other values stay the same.
pub fn map_texts(value: &Value, replace: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(replace(text)),
        Value::Array(list) => list.iter().map(|v| map_texts(v, replace)).collect(),
        Value::Object(map) => map.iter().map(|(k, v)| (k.clone(), map_texts(v, replace))).collect(),
        other => other.clone(),
    }
}

/// Write a JSON file atomically, with sorted keys and an indent of 2.
pub fn save_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> Result<()> {
    // through Value: its objects sort their keys
    let value = serde_json::to_value(data)?;
    write_atomic(path, serde_json::to_string_pretty(&value)?)
}
