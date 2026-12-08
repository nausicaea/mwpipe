//! The `collection_manifest` object of the v3 API (the body of `POST /collections`).
//!
//! These types are the wire format of the Nexus API. `publish` makes them from a mod list.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::collection::SourceKind;

/// The `collection_manifest` object of the v3 API (snake_case, no load order fields).
#[derive(Debug, Clone, Serialize)]
pub struct V3Manifest {
    pub info: BTreeMap<String, String>,
    pub mods: Vec<V3Mod>,
}

#[derive(Debug, Clone, Serialize)]
pub struct V3Mod {
    pub name: String,
    pub version: String,
    pub optional: bool,
    pub domain_name: String,
    pub source: V3Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct V3Source {
    #[serde(rename = "type")]
    pub kind: SourceKind,
    pub md5: Option<String>,
    pub update_policy: &'static str,
    pub logical_filename: String,
    #[serde(flatten)]
    pub location: V3Location,
}

/// Where a mod comes from: a Nexus mod file (string IDs in the v3 specification) or a URL.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum V3Location {
    Nexus { mod_id: String, file_id: String },
    Url { url: String },
}
