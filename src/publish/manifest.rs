//! The collection manifests (v3 API and Vortex collection.json) and the collection bundle.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use serde_json::Value;

use super::ListedMod;
use crate::bail;
use crate::collection::{Choices, LoadOrderEntry, ModOverrides, SourceKind};
use crate::util::{Context, Error, Result, file_name, which};

/// The collection information, in order: (snake_case key, value).
pub(super) type Info = Vec<(&'static str, String)>;

/// The collection information without empty values. Vortex uses camelCase keys.
fn info_object(info: &Info, camel: bool) -> BTreeMap<String, String> {
    let rename = |k: &'static str| match k {
        "author_url" if camel => "authorUrl",
        "domain_name" if camel => "domainName",
        other => other,
    };
    info.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (rename(k).to_string(), v.clone())).collect()
}

fn source_type(m: &ListedMod) -> SourceKind {
    if m.entry.is_nexus() { SourceKind::Nexus } else { SourceKind::Direct }
}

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

/// Where a mod comes from: a Nexus mod file or a URL.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Location {
    Nexus {
        #[serde(rename = "modId")]
        mod_id: u64,
        #[serde(rename = "fileId")]
        file_id: Option<u64>,
    },
    Url {
        url: String,
    },
}

/// collection.json as it is in a collection bundle (camelCase, with the plox load order).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VortexManifest {
    pub info: BTreeMap<String, String>,
    pub mods: Vec<VortexMod>,
    pub mod_rules: Vec<Value>,
    pub load_order: Vec<LoadOrderEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VortexMod {
    pub name: String,
    pub version: String,
    pub optional: bool,
    pub domain_name: String,
    pub author: String,
    pub source: VortexSource,
    /// Not part of the Vortex format: mwpipe reads it back, other tools ignore unknown keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mwpipe: Option<ModOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choices: Option<Choices>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VortexSource {
    #[serde(rename = "type")]
    pub kind: SourceKind,
    pub md5: Option<String>,
    pub update_policy: &'static str,
    pub logical_filename: String,
    #[serde(flatten)]
    pub location: Location,
}

/// The `collection_manifest` object of the v3 API.
pub fn v3_manifest(info: &Info, mods: &[ListedMod], game: &str) -> V3Manifest {
    let mods = mods
        .iter()
        .map(|m| {
            let location = match m.entry.mod_id {
                // a missing file ID was "None" in older versions
                Some(mod_id) => V3Location::Nexus { mod_id: mod_id.to_string(), file_id: m.file_id_str() },
                None => V3Location::Url { url: m.entry.url.clone() },
            };
            V3Mod {
                name: m.name.clone(),
                version: m.version.clone(),
                optional: false,
                domain_name: game.to_string(),
                source: V3Source {
                    kind: source_type(m),
                    md5: m.md5.clone(),
                    update_policy: "exact",
                    logical_filename: m.archive_name(),
                    location,
                },
                author: m.author.clone().filter(|a| !a.is_empty()),
            }
        })
        .collect();
    V3Manifest { info: info_object(info, false), mods }
}

/// collection.json for a collection bundle.
///
/// `mwpipe run` reads this format. If a loadOrder is present, it keeps the order without changes.
pub fn vortex_manifest(
    info: &Info,
    mods: &[ListedMod],
    game: &str,
    load_order: &[String],
    disabled: &[String],
) -> VortexManifest {
    let mods = mods
        .iter()
        .map(|m| {
            let location = match m.entry.mod_id {
                Some(mod_id) => Location::Nexus { mod_id, file_id: m.file_id },
                None => Location::Url { url: m.entry.url.clone() },
            };
            VortexMod {
                name: m.name.clone(),
                version: m.version.clone(),
                optional: false,
                domain_name: game.to_string(),
                author: m.author.clone().unwrap_or_default(),
                source: VortexSource {
                    kind: source_type(m),
                    md5: m.md5.clone(),
                    update_policy: "exact",
                    logical_filename: m.archive_name(),
                    location,
                },
                mwpipe: (!m.data.is_empty())
                    .then(|| ModOverrides { data: Some(m.data.clone()), ..ModOverrides::default() }),
                choices: m.choices(),
            }
        })
        .collect();
    let order = load_order.iter().map(|n| LoadOrderEntry::new(n, true));
    let off = disabled.iter().map(|n| LoadOrderEntry::new(n, false));
    VortexManifest {
        info: info_object(info, true),
        mods,
        mod_rules: Vec::new(),
        load_order: order.chain(off).collect(),
    }
}

/// Pack out_dir/collection.json. Use .7z (the Vortex format) if 7-Zip is available. Otherwise use .zip.
pub fn make_bundle(out_dir: &Path) -> Result<PathBuf> {
    make_bundle_with(out_dir, which("7z"))
}

pub(super) fn make_bundle_with(out_dir: &Path, seven: Option<PathBuf>) -> Result<PathBuf> {
    let bundle = out_dir.join(if seven.is_some() { "collection.7z" } else { "collection.zip" });
    for stale in ["collection.7z", "collection.zip"] {
        let _ = fs::remove_file(out_dir.join(stale));
    }
    match seven {
        Some(seven) => {
            let output = Command::new(&seven)
                .args(["a", "-t7z", "-bso0", "-bsp0", &file_name(&bundle), "collection.json"])
                .current_dir(out_dir)
                .output()
                .map_err(|err| Error::new(format!("7z failed: {err}")))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stderr: Vec<char> = stderr.trim().chars().collect();
                let tail: String = stderr[stderr.len().saturating_sub(300)..].iter().collect();
                bail!("7z failed: {tail}");
            }
        }
        None => {
            let source = out_dir.join("collection.json");
            let data = fs::read(&source).ctx(&source)?;
            let file = fs::File::create(&bundle).ctx(&bundle)?;
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            let zip_err = |err: zip::result::ZipError| Error::new(format!("{}: {err}", bundle.display()));
            zip.start_file("collection.json", options).map_err(zip_err)?;
            zip.write_all(&data).ctx(&bundle)?;
            zip.finish().map_err(zip_err)?;
        }
    }
    Ok(bundle)
}
