//! The IDs of the Nexus API. A mod ID and a file ID are both numbers. Separate types make sure that the code
//! does not give one in place of the other.
//!
//! The types are transparent for serde: the JSON text is the number, as before.

use serde::{Deserialize, Deserializer, Serialize};

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub u64);

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }

        impl std::str::FromStr for $name {
            type Err = std::num::ParseIntError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                text.parse().map($name)
            }
        }
    };
}

id_type!(
    /// The ID of a mod page (the number in `/mods/{id}`).
    ModId
);
id_type!(
    /// The ID of one file of a mod. It is unique in a game (`game_scoped_id` in the v3 API).
    FileId
);

/// Deserialize a file ID with the rules of `json::number` (a number or a text with digits).
pub fn file_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<FileId>, D::Error> {
    Ok(crate::json::number(d)?.map(FileId))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::json;

    use super::*;

    #[rstest]
    #[case::mod_id(json!(ModId(42)), json!(42))]
    #[case::file_id(json!(FileId(7)), json!(7))]
    #[case::optional_none(json!(None::<FileId>), json!(null))]
    fn ids_serialize_as_numbers(#[case] value: serde_json::Value, #[case] expected: serde_json::Value) {
        assert_eq!(value, expected);
    }

    #[rstest]
    #[case::number(json!(7), Some(FileId(7)))]
    #[case::text(json!("7"), Some(FileId(7)))]
    #[case::missing(json!(null), None)]
    fn file_ids_from_the_api(#[case] value: serde_json::Value, #[case] expected: Option<FileId>) {
        assert_eq!(file_id(value).unwrap(), expected);
    }

    #[test]
    fn ids_show_and_parse_as_numbers() {
        assert_eq!(ModId(42).to_string(), "42");
        assert_eq!("7".parse::<FileId>().unwrap(), FileId(7));
        assert!("x".parse::<ModId>().is_err());
    }
}
