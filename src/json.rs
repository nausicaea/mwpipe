//! serde helpers for the JSON that Vortex, the Nexus APIs, older mwpipe versions and users write.
//!
//! These sources do not always use one type for one field: an ID can be a number or a string, a flag can be
//! `true`, `1` or `"yes"`. The helpers accept each form that older versions accepted. A field with an
//! unexpected type gets its default value; it does not make the whole file invalid.

use std::fmt;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

/// An ID that the source writes as a number (5) or as a string ("5"). It keeps the text of the value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(pub String);

impl Id {
    /// The ID as a whole number, if it is one.
    pub fn as_u64(&self) -> Option<u64> {
        self.0.trim().parse().ok()
    }

    /// False for an empty ID and for 0 (Vortex writes these for "no ID").
    pub fn is_set(&self) -> bool {
        !self.0.is_empty() && self.0.parse::<f64>() != Ok(0.0)
    }

    /// The text of an optional ID. "None" for a missing ID: the stored keys of older versions use this text.
    pub fn show(id: Option<&Id>) -> String {
        id.map_or_else(|| "None".to_string(), |id| id.0.clone())
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<u64> for Id {
    fn from(n: u64) -> Self {
        Id(n.to_string())
    }
}

impl From<&str> for Id {
    fn from(s: &str) -> Self {
        Id(s.to_string())
    }
}

impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match Value::deserialize(d)? {
            Value::String(s) => Ok(Id(s)),
            Value::Number(n) => Ok(Id(n.to_string())),
            other => Err(serde::de::Error::custom(format!("not an ID: {other}"))),
        }
    }
}

impl Serialize for Id {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

/// Python truthiness of a JSON value: null, false, 0, "", [] and {} are false.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// A flag: any value that is not null, false, 0, "", [] or {} is true.
pub fn truthy<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(is_truthy(&Value::deserialize(d)?))
}

/// The value, or its default if the JSON has another type.
pub fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned + Default>(d: D) -> Result<T, D::Error> {
    Ok(T::deserialize(Value::deserialize(d)?).unwrap_or_default())
}

/// The text of a scalar as older versions showed it (numbers as digits, true as "True").
/// None for null, objects and arrays.
fn scalar_text(value: Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if b { "True" } else { "False" }.to_string()),
        _ => None,
    }
}

/// Text that is not empty: None for null, false, "" and for values that are not scalars.
pub fn text<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(if is_truthy(&value) { scalar_text(value) } else { None })
}

/// A list of texts. Each scalar becomes text; other items and other types are ignored.
pub fn texts<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(items) => items.into_iter().filter_map(scalar_text).collect(),
        _ => Vec::new(),
    })
}

/// A list of paths: `texts` as `PathBuf`s.
pub fn paths<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<PathBuf>, D::Error> {
    Ok(texts(d)?.into_iter().map(PathBuf::from).collect())
}

/// A map of texts. Each scalar value becomes text; other values are ignored.
pub fn text_map<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(String, String)>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Object(map) => map.into_iter().filter_map(|(k, v)| scalar_text(v).map(|v| (k, v))).collect(),
        _ => Vec::new(),
    })
}

/// A whole number from a JSON number or a numeric string ("123").
pub fn number<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    })
}

/// The `[]` of a struct field that is a list of objects: items with another shape are ignored.
pub fn items<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Vec<T>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Array(items) => items.into_iter().filter_map(|item| T::deserialize(item).ok()).collect(),
        _ => Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Deserialize)]
    struct Sample {
        #[serde(default, deserialize_with = "lenient")]
        id: Option<Id>,
        #[serde(default, deserialize_with = "truthy")]
        flag: bool,
        #[serde(default, deserialize_with = "text")]
        name: Option<String>,
        #[serde(default, deserialize_with = "texts")]
        list: Vec<String>,
        #[serde(default, deserialize_with = "number")]
        size: Option<u64>,
    }

    fn sample(value: Value) -> Sample {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn ids_take_numbers_and_strings() {
        assert_eq!(sample(json!({"id": 5})).id, Some(Id::from(5)));
        assert_eq!(sample(json!({"id": "7"})).id.unwrap().as_u64(), Some(7));
        assert_eq!(sample(json!({"id": [1]})).id, None);
        assert_eq!(Id::show(None), "None");
        assert!(!Id::from(0).is_set() && !Id::from("").is_set() && Id::from("x").is_set());
    }

    #[test]
    fn python_values() {
        let s = sample(json!({"flag": "yes", "name": 3, "list": ["a", 1, true, null, {}], "size": " 12 "}));
        assert!(s.flag);
        assert_eq!(s.name.as_deref(), Some("3"));
        assert_eq!(s.list, ["a", "1", "True"]);
        assert_eq!(s.size, Some(12));
        let empty = sample(json!({"flag": 0, "name": "", "list": "a", "size": -1}));
        assert!(!empty.flag && empty.name.is_none() && empty.list.is_empty() && empty.size.is_none());
    }
}
