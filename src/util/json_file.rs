//! JSON files of the state and cache directories.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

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
