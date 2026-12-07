//! Change a mod list to a Nexus collection.
//!
//!   resolve   change each Nexus URL to a mod name, version and file ID (v3 API); other HTTPS URLs stay "direct"
//!   download  every archive into the downloads cache (the cache uses the MD5, so a new run is fast)
//!   install   into a scratch openmw.cfg in the build directory (not into your real openmw.cfg)
//!   sort      plox sorts the plugins. The result is the load order of the collection
//!   bundle    collection.json (with the load order) in an archive
//!   upload    upload session, finalise, then create the collection (or a new revision of a collection)
//!   install   (--install, in place of upload) the steps of `mwpipe run` on collection.json, into the real setup
//!
//! The code creates the collection as a draft revision. The order of the mods in the list is the
//! data directory order. Later entries override earlier entries (OpenMW data= semantics).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bail;
use crate::collection::{
    Choice, ChoiceGroup, ChoiceStep, Choices, LoadOrderEntry, ModOverrides, Overrides, SourceKind,
};
use crate::json::Id;
use crate::modlist::{FomodOption, ModEntry, Pick, PickTarget, parse_mod_list};
use crate::nexus::{CollectionData, ModFile, Nexus, filename_from_url, parse_collection_ref};
use crate::pipeline::{BASE_MASTERS, Current, Options, Pipeline, SortMode, Step, collection_dir_name, plugins_by_name};
use crate::settings::Settings;
use crate::tools::Runner;
use crate::util::{
    Context, Error, Result, UrlParts, file_name, load_json_or_default, save_json, split_ext, unquote, which,
};

const COLLECTION_SCHEMA_VORTEX: u64 = 1; // GraphQL docs: 1 = Vortex, 2 = Wabbajack
const DEFAULT_GAME: &str = "morrowind";
const NAME_LIMITS: (usize, usize) = (3, 36); // enforced by the v3 spec
const SUMMARY_LIMIT: usize = 255;
const GENERIC_SEGMENTS: &[&str] = &["download", "raw", "-", ""];
const MAGIC_SUFFIX: &[(&[u8], &str)] = &[(b"PK\x03\x04", ".zip"), (b"7z\xbc\xaf\x27\x1c", ".7z"), (b"Rar!", ".rar")];

/// A mod of a mod list after resolution: the list entry with the name, version, file ID and archive.
#[derive(Debug, Clone)]
pub struct ListedMod {
    pub entry: ModEntry,
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    pub adult: bool,
    pub file_id: Option<u64>,
    pub size: Option<u64>,
    pub archive: Option<PathBuf>,
    pub md5: Option<String>,
    pub data: Vec<String>,       // archive folders picked by "+ url | folder" lines
    pub fomod: Vec<FomodOption>, // from "+ url | a > b > c"
}

impl ListedMod {
    fn new(entry: ModEntry, name: String, version: String) -> Self {
        ListedMod {
            entry,
            name,
            version,
            author: None,
            adult: false,
            file_id: None,
            size: None,
            archive: None,
            md5: None,
            data: Vec::new(),
            fomod: Vec::new(),
        }
    }

    /// The picks in the Vortex collection.json format (names only; the code does not know the Vortex option index).
    pub fn choices(&self) -> Option<Choices> {
        let mut steps: IndexMap<&str, IndexMap<&str, Vec<Choice>>> = IndexMap::new();
        for pick in &self.fomod {
            let choice = Choice { name: Some(pick.option.clone()), index: None };
            steps.entry(&pick.step).or_default().entry(&pick.group).or_default().push(choice);
        }
        if steps.is_empty() {
            return None;
        }
        let options = steps
            .into_iter()
            .map(|(step, groups)| ChoiceStep {
                name: step.to_string(),
                groups: groups
                    .into_iter()
                    .map(|(name, choices)| ChoiceGroup { name: name.to_string(), choices })
                    .collect(),
            })
            .collect();
        Some(Choices { kind: Some("fomod".to_string()), options })
    }

    fn file_id_str(&self) -> String {
        self.file_id.map_or_else(|| "None".to_string(), |f| f.to_string())
    }

    /// The key that collection::Mod uses to find the overrides of this mod.
    pub fn override_key(&self) -> String {
        match self.entry.mod_id {
            Some(mod_id) => format!("{mod_id}-{}", self.file_id_str()),
            None => self.name.clone(),
        }
    }

    fn cache_key(&self) -> String {
        let e = &self.entry;
        match e.mod_id {
            Some(mod_id) => format!("{}/{mod_id}/{}", e.game.as_deref().unwrap_or("None"), self.file_id_str()),
            None => e.url.clone(),
        }
    }

    fn archive_name(&self) -> String {
        self.archive.as_deref().map(file_name).unwrap_or_default()
    }
}

// -- resolving and downloading ---------------------------------------------------------------------

/// A readable name for a URL that is not Nexus: the project in a GitLab or GitHub path, or else the file stem.
pub fn direct_name(url: &str) -> String {
    let parts = UrlParts::split(url);
    let segments: Vec<String> = parts.path.split('/').filter(|s| !s.is_empty()).map(unquote).collect();
    if let Some(index) = segments.iter().position(|s| s == "-").filter(|i| *i > 0) {
        return segments[index - 1].clone();
    }
    if let Some(last) = segments.last().filter(|s| !GENERIC_SEGMENTS.contains(&s.as_str())) {
        return split_ext(last).0.to_string();
    }
    let host = parts.hostname();
    if host.is_empty() { "download".to_string() } else { host }
}

/// Write a hint if a line has no file_id, the code used the primary file, and the mod has other current files.
fn file_choices_hint(client: &dyn Nexus, entry: &ModEntry, mod_name: &str, picked: u64) {
    let (game, mod_id) = (entry.game.as_deref().unwrap_or(""), entry.mod_id.unwrap_or(0));
    let files: Vec<ModFile> = client
        .mod_files(game, mod_id)
        .into_iter()
        .filter(|f| matches!(f.category_name.as_deref(), Some("MAIN" | "OPTIONAL")) && f.file_id.is_some())
        .collect();
    if files.len() < 2 {
        return;
    }
    let display = |f: &ModFile| f.name.clone().or_else(|| f.file_name.clone()).unwrap_or_else(|| "file".to_string());
    let names: Vec<String> = files.iter().map(display).collect();
    // files that share a display name are told apart by their file name or version
    let label = |f: &ModFile| {
        let mut name = display(f);
        if names.iter().filter(|n| **n == name).count() > 1
            && let Some(extra) = f.file_name.clone().or_else(|| f.version.clone()).filter(|e| *e != name)
        {
            name = format!("{name} [{extra}]");
        }
        format!("{name} ({})", f.file_id.unwrap_or_default())
    };
    let primary = files.iter().find(|f| f.file_id == Some(picked)).map_or_else(|| picked.to_string(), label);
    let mut shown = files.iter().take(6).map(label).collect::<Vec<_>>().join(", ");
    if files.len() > 6 {
        shown.push_str(&format!(", and {} more", files.len() - 6));
    }
    log::info!(
        "{mod_name} (mod {mod_id}): no file_id given, using the primary file {primary}; the mod offers {} files: {shown}. \
         Add ?file_id=N to select one or more files.",
        files.len()
    );
}

fn resolve_one(client: &dyn Nexus, entry: &ModEntry) -> Result<ListedMod> {
    let game = entry.game.as_deref().unwrap_or("");
    let page = client.mod_info(game, entry.mod_id.unwrap_or(0))?;
    let name = page.name.clone().unwrap_or_else(|| "None".to_string());
    let file_id = match entry.file_id {
        Some(file_id) => file_id,
        None => {
            let Some(file_id) = page.main_file_version.as_ref().and_then(|m| m.game_scoped_id) else {
                bail!("it has no main file that you can download (no file passed the security scan)");
            };
            file_choices_hint(client, entry, &name, file_id);
            file_id
        }
    };
    let version = client.file_version(game, file_id)?;
    let mut module =
        ListedMod::new(entry.clone(), name, version.version.or(page.version).unwrap_or_else(|| "unknown".to_string()));
    module.author = page.author;
    module.adult = page.adult_content;
    module.file_id = Some(file_id);
    module.size = version.size_in_bytes;
    log::info!("resolved {} {} (file {file_id})", module.name, module.version);
    Ok(module)
}

pub fn resolve(client: &dyn Nexus, entries: &[ModEntry], allow_missing: bool) -> Result<Vec<ListedMod>> {
    let mut mods = Vec::new();
    let mut problems = Vec::new();
    for entry in entries {
        if !entry.is_nexus() {
            mods.push(ListedMod::new(entry.clone(), direct_name(&entry.url), "unknown".to_string()));
            continue;
        }
        match resolve_one(client, entry) {
            Ok(module) => mods.push(module),
            Err(err) => problems.push(format!("- {}: {err}", entry.url)), // includes API errors (404, 403, 451 for adult mods, ...)
        }
    }
    if !problems.is_empty() {
        let report = format!("Could not resolve:\n{}", problems.join("\n"));
        if !allow_missing {
            bail!("{report}\nCorrect the list, or use --allow-missing to omit these mods.");
        }
        log::warn!("{report}\nleaving them out");
    }
    Ok(mods)
}

/// Direct downloads often end in '/download'. Give the archive its real name.
fn sniff_suffix(path: &Path) -> Result<PathBuf> {
    let mut head = Vec::new();
    fs::File::open(path).ctx(path)?.take(8).read_to_end(&mut head).ctx(path)?;
    for (magic, suffix) in MAGIC_SUFFIX {
        if head.starts_with(magic) {
            let renamed = path.with_file_name(format!("{}{suffix}", file_name(path)));
            fs::rename(path, &renamed).ctx(path)?;
            return Ok(renamed);
        }
    }
    Ok(path.to_path_buf())
}

/// The first of `names` that is in the downloads directory already (with the correct size, if the size is known).
fn existing(downloads: &Path, names: &[String], size: Option<u64>) -> Option<PathBuf> {
    names
        .iter()
        .map(|n| downloads.join(n))
        .find(|p| p.is_file() && size.is_none_or(|s| fs::metadata(p).is_ok_and(|m| m.len() == s)))
}

/// Earlier downloads of a direct URL: '<stem>' or '<stem>.<suffix>' (the code finds the suffix later).
fn direct_candidates(downloads: &Path, stem: &str) -> Vec<String> {
    let mut names: Vec<String> = crate::util::sorted_dir(downloads)
        .into_iter()
        .filter(|f| f.is_file())
        .map(|f| file_name(&f))
        .filter(|n| split_ext(n).1 != ".part" && (n == stem || n.starts_with(&format!("{stem}."))))
        .collect();
    names.sort();
    names
}

/// A file of the downloads cache in the archive index (cache/archives.json).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ArchiveRecord {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub md5: String,
}

/// Set `archive` and `md5` for every mod. Download only the files that are not in the downloads cache.
///
/// The index (mod to file) is in the cache directory. All collections use it. If the index is
/// missing or old, the code adopts the files in the downloads directory by name and size. If a new
/// download is identical to an existing file, the code merges it into that file.
pub fn fetch_archives(
    pipe: &mut Pipeline,
    client: &dyn Nexus,
    mods: &mut [ListedMod],
    index_file: &Path,
    legacy_index: Option<&Path>,
) -> Result<()> {
    let mut index: BTreeMap<String, ArchiveRecord> = match legacy_index {
        Some(legacy) => load_json_or_default(legacy)?,
        None => BTreeMap::new(),
    };
    index.extend(load_json_or_default::<BTreeMap<String, ArchiveRecord>>(index_file)?);
    let downloads = pipe.settings.downloads_dir.clone();
    for module in mods.iter_mut() {
        let key = module.cache_key();
        if let Some(record) = index.get(&key) {
            let path = downloads.join(&record.file);
            if !record.file.is_empty() && path.is_file() {
                let digest = pipe.md5(&path)?;
                if digest == record.md5 {
                    module.archive = Some(path);
                    module.md5 = Some(digest);
                    continue;
                }
            }
        }
        let e = &module.entry;
        let (url, mut name, found) = if let (Some(mod_id), Some(file_id)) = (e.mod_id, module.file_id) {
            client.require_premium()?;
            let url = client.file_url(e.game.as_deref().unwrap_or(""), mod_id, file_id)?;
            let name = filename_from_url(&url, &format!("{mod_id}-{file_id}.archive"));
            let prefixed = format!("{mod_id}-{file_id}-{name}"); // older versions renamed on a name clash
            let found = existing(&downloads, &[name.clone(), prefixed.clone()], module.size);
            let name = if found.is_none() && downloads.join(&name).exists() { prefixed } else { name }; // same name, other content: keep both
            (url, name, found)
        } else {
            let url = e.url.clone();
            let parts = UrlParts::split(&url);
            let id = parts.path.split('/').find(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
            let name = match id {
                Some(id) => format!("{}-{id}", module.name),
                None => module.name.clone(),
            };
            let found = direct_candidates(&downloads, &name).first().map(|n| downloads.join(n));
            (url, name, found)
        };
        let dest = match found {
            Some(found) => {
                log::info!("already downloaded: {}", file_name(&found));
                found
            }
            None => {
                let mut dest = downloads.join(&name);
                client.download(&url, &dest, None)?;
                if !module.entry.is_nexus() {
                    dest = sniff_suffix(&dest)?;
                    name = file_name(&dest);
                }
                let _ = &name;
                // same bytes under another name: keep one copy
                match pipe.dedupe_downloads(Some(&dest))?.into_iter().next() {
                    Some(duplicate) => duplicate.kept,
                    None => dest,
                }
            }
        };
        let md5 = pipe.md5(&dest)?;
        index.insert(key, ArchiveRecord { file: file_name(&dest), md5: md5.clone() });
        module.archive = Some(dest);
        module.md5 = Some(md5);
        save_json(index_file, &index)?;
    }
    Ok(())
}

/// Give each `+` line to the file that it names. This needs the resolved file IDs. A list line without
/// file_id means the primary file of the mod.
pub fn apply_picks(picks: &[Pick], mods: &mut [ListedMod]) -> Result<()> {
    let mut problems = Vec::new();
    for pick in picks {
        let found =
            mods.iter_mut().find(|m| pick.applies_to(m.entry.game.as_deref(), m.entry.mod_id, m.file_id, &m.entry.url));
        let Some(found) = found else {
            let r = &pick.reference;
            let ids: Vec<String> = mods
                .iter()
                .filter(|m| r.is_nexus() && (&m.entry.game, m.entry.mod_id) == (&r.game, r.mod_id))
                .map(ListedMod::file_id_str)
                .collect();
            if ids.is_empty() {
                log::warn!("line {}: '+' of a mod that is not in the collection is ignored: {}", pick.line, r.url);
            } else {
                // the mod is there, but not that file
                let file = r.file_id.map_or_else(|| "None".to_string(), |f| f.to_string());
                problems.push(format!(
                    "line {}: file {file} of that mod is not in the list (it has {}): {}",
                    pick.line,
                    ids.join(", "),
                    r.url
                ));
            }
            continue;
        };
        match &pick.target {
            PickTarget::Folder(folder) => found.data.push(folder.clone()),
            PickTarget::Fomod(option) => found.fomod.push(option.clone()),
        }
    }
    if !problems.is_empty() {
        return Err(Error::new(format!("Invalid mod list:\n  {}", problems.join("\n  "))));
    }
    Ok(())
}

// -- manifests -------------------------------------------------------------------------------------

/// The collection information, in order: (snake_case key, value).
type Info = Vec<(&'static str, String)>;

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

fn make_bundle_with(out_dir: &Path, seven: Option<PathBuf>) -> Result<PathBuf> {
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

// -- collection names ------------------------------------------------------------------------------

/// A collection that build-collection uploaded (state/collections.json, by collection ID).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct KnownCollection {
    #[serde(default, deserialize_with = "crate::json::text")]
    pub name: Option<String>,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub game: Option<String>,
}

type KnownCollections = BTreeMap<String, KnownCollection>;

/// The name of an existing collection, from the Nexus API or from an earlier run.
fn known_collection_name(settings: &Settings, client: &dyn Nexus, game: &str, reference: &str) -> Result<String> {
    let mut known: KnownCollections = load_json_or_default(&settings.state_dir.join("collections.json"))?;
    let name = client
        .collection_name(game, reference)
        .filter(|n| !n.is_empty())
        .or_else(|| known.remove(reference).and_then(|r| r.name));
    let Some(name) = name else {
        bail!(
            "Cannot find the name of collection {reference:?}. Use --name one time. mwpipe then remembers it. \
             (--collection-id takes the numeric id.)"
        );
    };
    log::info!("collection {reference} is named {name:?}");
    Ok(name)
}

/// Return (numeric ID, name) of an existing collection.
///
/// `reference` is a numeric ID, a slug (`qheyjt`), a slug and revision (`qheyjt@1`) or a collection URL.
/// For a numeric ID, the name is None: known_collection_name() finds it.
fn resolve_collection_id(client: &dyn Nexus, game: &str, reference: &str) -> Result<(String, Option<String>)> {
    let reference = reference.trim();
    if !reference.is_empty() && reference.chars().all(|c| c.is_ascii_digit()) {
        return Ok((reference.to_string(), None));
    }
    let info = client.collection_info(&parse_collection_ref(reference, game)?)?;
    if info.game != game {
        bail!(
            "Collection {} is for {}, but the mod list is for {game}. Use --game to select the game.",
            info.slug,
            info.game
        );
    }
    let revision = info.revision.map_or_else(|| "None".to_string(), |r| r.to_string());
    log::info!(
        "collection {} ({:?}, revision {revision}) has the ID {}",
        info.slug,
        info.name.as_deref().unwrap_or("None"),
        info.id
    );
    Ok((info.id, info.name))
}

// -- orchestration -----------------------------------------------------------------------------

/// The options of `build-collection`.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    pub name: Option<String>,
    pub summary: String,
    pub description: String,
    pub game: Option<String>,
    pub collection_id: Option<String>,
    pub no_upload: bool,
    pub output_dir: Option<PathBuf>,
    pub allow_missing: bool,
    /// With Some: do not upload. Install the build into the real setup with these steps.
    pub install_steps: Option<Vec<Step>>,
    pub pipeline_options: Options,
}

fn client_factory(client: &Rc<dyn Nexus>) -> crate::pipeline::ClientFactory {
    let client = client.clone();
    Box::new(move || Ok(client.clone()))
}

/// Install a built collection.json into the real setup of the user, as `mwpipe run` installs a fetched collection.
///
/// The file becomes the current collection. Thus a later `mwpipe run` without a collection uses it again.
fn install_build(
    settings: &Settings,
    client: &Rc<dyn Nexus>,
    runner: &Rc<dyn Runner>,
    manifest: &Path,
    mut current: Current,
    steps: &[Step],
    options: &Options,
) -> Result<()> {
    let target = settings.state_dir.join("collections").join(format!("modlist-{}", current.slug));
    fs::create_dir_all(&target).ctx(&target)?;
    fs::copy(manifest, target.join("collection.json")).ctx(manifest)?;
    let mut pipe = Pipeline::new(settings.clone(), options.clone())?
        .with_client(client_factory(client))
        .with_runner(runner.clone());
    current.dir = target.strip_prefix(&settings.state_dir).unwrap_or(&target).to_path_buf();
    save_json(&pipe.current_file, &current)?;
    pipe.run(steps, None)
}

/// What build-collection did.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BuildResult {
    pub mods: usize,
    pub plugins: usize,
    pub disabled: Vec<String>,
    pub bundle: PathBuf,
    pub output_dir: PathBuf,
    /// The ModData folder of an install (--install).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The page of a new collection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Build a collection from a mod list. Then upload it, or (with install_steps) install it into the real setup.
pub fn build_collection(
    settings: &Settings,
    client: Rc<dyn Nexus>,
    runner: Rc<dyn Runner>,
    modlist: &str,
    opts: &BuildOptions,
) -> Result<BuildResult> {
    if opts.summary.chars().count() > SUMMARY_LIMIT {
        bail!("The summary can have a maximum of {SUMMARY_LIMIT} characters.");
    }
    let parsed = parse_mod_list(modlist)?;
    let game = opts
        .game
        .clone()
        .filter(|g| !g.is_empty())
        .or_else(|| parsed.entries.iter().find(|e| e.is_nexus()).and_then(|e| e.game.clone()))
        .unwrap_or_else(|| DEFAULT_GAME.to_string());
    client.require_premium()?; // downloads need it; fail before doing any work
    let mut name = opts.name.clone().filter(|n| !n.is_empty());
    let mut collection_id = opts.collection_id.clone().filter(|c| !c.is_empty());
    if let Some(reference) = &collection_id {
        // a slug or URL becomes the numeric ID that the upload needs
        let (id, found_name) = resolve_collection_id(client.as_ref(), &game, reference)?;
        collection_id = Some(id);
        name = name.or(found_name.filter(|n| !n.is_empty()));
    }
    if let (None, Some(id)) = (&name, &collection_id) {
        // a new revision keeps the name of the collection
        name = Some(known_collection_name(settings, client.as_ref(), &game, id)?);
    }
    let Some(name) = name else {
        bail!("Use --name (or --collection-id, to use the name of an existing collection).");
    };
    let length = name.chars().count();
    if !(NAME_LIMITS.0..=NAME_LIMITS.1).contains(&length) {
        bail!("The collection name must have {} to {} characters: {name:?}", NAME_LIMITS.0, NAME_LIMITS.1);
    }
    let mut mods = resolve(client.as_ref(), &parsed.entries, opts.allow_missing)?;
    if mods.is_empty() {
        bail!("No mods are left for the collection.");
    }

    let slug = collection_dir_name(&name);
    let build_dir = settings.state_dir.join("builds").join(&slug);
    let out_dir = opts.output_dir.clone().unwrap_or_else(|| build_dir.join("out"));
    // A private pipeline with its own state, openmw.cfg and ModData. It does not change the real setup of the user
    // (including a ModData/<collection name> from `mwpipe run`).
    fs::create_dir_all(&build_dir).ctx(&build_dir)?;
    apply_picks(&parsed.picks, &mut mods)?;
    let chosen = mods
        .iter()
        .filter(|m| !m.data.is_empty())
        .map(|m| (m.override_key(), ModOverrides { data: Some(m.data.clone()), ..ModOverrides::default() }))
        .collect();
    // the overrides.json of the user is not used
    let overrides = Overrides {
        disable: parsed.disabled.clone(),
        plox_rules: parsed.rules.clone(),
        mods: chosen,
        ..Overrides::default()
    };
    save_json(&build_dir.join("overrides.json"), &overrides)?;
    let scratch = Settings {
        openmw_cfg: build_dir.join("openmw.cfg"),
        state_dir: build_dir.clone(),
        mods_dir: build_dir.join("ModData"),
        generated_dir: build_dir.join("Generated"),
        overrides_file: build_dir.join("overrides.json"),
        dry_run: false,
        ..settings.clone()
    };
    let scratch_options =
        Options { sort_mode: SortMode::Plox, plugins_only: true, show_options: true, ..Options::default() };
    let mut pipe = Pipeline::new(scratch.clone(), scratch_options)?
        .with_client(client_factory(&client))
        .with_runner(runner.clone());
    scratch.ensure_dirs()?;
    pipe.check_morrowind_data()?; // before the downloads: the load order needs Morrowind.esm
    fs::create_dir_all(&out_dir).ctx(&out_dir)?;

    log::info!("== download ==");
    fetch_archives(
        &mut pipe,
        client.as_ref(),
        &mut mods,
        &settings.cache_dir.join("archives.json"),
        Some(&build_dir.join("archives.json")),
    )?;

    let draft_dir = build_dir.join("draft");
    fs::create_dir_all(&draft_dir).ctx(&draft_dir)?;
    let draft = vortex_manifest(&vec![("name", name.clone())], &mods, &game, &[], &[]); // has the '+' picks that the install reads
    save_json(&draft_dir.join("collection.json"), &draft)?;
    let current = Current { slug: slug.clone(), game: game.clone(), name: name.clone(), ..Current::default() };
    save_json(&pipe.current_file, &Current { dir: PathBuf::from("draft"), ..current.clone() })?;
    log::info!("== install, configure, sort (plox) ==");
    pipe.run(&[Step::Install, Step::Configure, Step::Sort], None)?;
    let present = plugins_by_name(&pipe.load_cfg()?.data);
    for plugin in &parsed.disabled {
        if !present.contains_key(&plugin.to_lowercase()) {
            log::warn!("'- {plugin}' does not match a plugin of the listed mods (check the spelling)");
        }
    }
    // The base masters stay in the exported order, because a rule can put a plugin before Bloodmoon.esm.
    let load_order = pipe.load_cfg()?.content;
    let base: HashSet<String> = BASE_MASTERS.iter().map(|m| m.to_lowercase()).collect();
    let plugin_count = load_order.iter().filter(|c| !base.contains(&c.to_lowercase())).count();
    log::info!("plox load order: {plugin_count} plugins");

    let user = client.user()?;
    let author_url = match user.user_id.filter(Id::is_set) {
        Some(id) => format!("https://www.nexusmods.com/users/{id}"),
        None => String::new(),
    };
    let description = if opts.description.is_empty() {
        format!("{} mods for OpenMW, assembled with mwpipe. Plugins are sorted with plox.", mods.len())
    } else {
        opts.description.clone()
    };
    let info: Info = vec![
        ("author", user.name.unwrap_or_else(|| "unknown".to_string())),
        ("author_url", author_url),
        ("name", name.clone()),
        ("summary", opts.summary.clone()),
        ("description", description),
        ("domain_name", game.clone()),
    ];
    let collection_data = CollectionData {
        adult_content: mods.iter().any(|m| m.adult),
        collection_manifest: v3_manifest(&info, &mods, &game),
        collection_schema_id: COLLECTION_SCHEMA_VORTEX,
    };
    save_json(&out_dir.join("collection.json"), &vortex_manifest(&info, &mods, &game, &load_order, &parsed.disabled))?;
    save_json(&out_dir.join("collection-data.json"), &collection_data)?;
    let order_file = out_dir.join("load-order.txt");
    fs::write(&order_file, load_order.join("\n") + "\n").ctx(&order_file)?;
    let bundle = make_bundle(&out_dir)?;
    let mut result = BuildResult {
        mods: mods.len(),
        plugins: plugin_count,
        disabled: parsed.disabled.clone(),
        bundle: bundle.clone(),
        output_dir: out_dir.clone(),
        ..BuildResult::default()
    };
    if let Some(steps) = &opts.install_steps {
        log::info!("== install into {} (no upload) ==", settings.openmw_cfg.display());
        let current = Current { modlist: true, ..current };
        install_build(
            settings,
            &client,
            &runner,
            &out_dir.join("collection.json"),
            current,
            steps,
            &opts.pipeline_options,
        )?;
        result.installed = Some(settings.mods_dir.join(&slug));
        return Ok(result);
    }
    if opts.no_upload {
        log::info!("--no-upload: mwpipe did not send anything. The files are in {}", out_dir.display());
        return Ok(result);
    }

    log::info!("== upload ==");
    let upload_id = client.upload_file(&bundle, &file_name(&bundle))?;
    let created = client.create_collection(&upload_id, &collection_data, collection_id.as_deref())?;
    let known_file = settings.state_dir.join("collections.json");
    let mut known: KnownCollections = load_json_or_default(&known_file)?;
    let created_id = Id::show(created.id.as_ref());
    let record = KnownCollection { name: Some(name), slug: created.slug.clone(), game: Some(game.clone()) };
    known.insert(created_id.clone(), record);
    save_json(&known_file, &known)?;
    result.collection_id = Some(collection_id.clone().unwrap_or(created_id));
    result.revision = created.revision_number;
    result.status = created.revision_status;
    if collection_id.is_none() {
        let slug = created.slug.as_deref().unwrap_or("None");
        result.url = Some(format!("https://www.nexusmods.com/games/{game}/collections/{slug}"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection::Collection;
    use crate::testutil::{FakeClient, settings, tmp, touch, zip_bytes};
    use crate::tools::tests::FnRunner;
    use serde_json::json;
    use std::cell::RefCell;

    const MOD1: &str = "https://www.nexusmods.com/morrowind/mods/1\n";
    const MOD12: &str = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/2\n";

    struct Env {
        _dir: tempfile::TempDir,
        settings: Settings,
    }

    fn env() -> Env {
        let dir = tmp();
        let s = settings(dir.path());
        touch(&s.morrowind_data.join("Morrowind.esm"), b"x");
        Env { _dir: dir, settings: s }
    }

    /// A fake plox: reverse the plugin order, like a real re-sort.
    fn fake_plox() -> Rc<dyn Runner> {
        Rc::new(FnRunner::new(|_: &[String], cfg: &Path, _: &Path| {
            let text = fs::read_to_string(cfg).unwrap();
            let (content, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with("content="));
            let is_base = |l: &&str| {
                let l = l.to_lowercase();
                ["morrowind.esm", "tribunal.esm", "bloodmoon.esm"].iter().any(|b| l.ends_with(b))
            };
            let (base, others): (Vec<&str>, Vec<&str>) = content.into_iter().partition(is_base);
            let lines: Vec<&str> = rest.into_iter().chain(base).chain(others.into_iter().rev()).collect();
            fs::write(cfg, lines.join("\n") + "\n").unwrap();
            Ok(())
        }))
    }

    fn opts(name: Option<&str>) -> BuildOptions {
        BuildOptions { name: name.map(String::from), ..BuildOptions::default() }
    }

    fn no_upload(name: &str) -> BuildOptions {
        BuildOptions { no_upload: true, ..opts(Some(name)) }
    }

    fn build_with(
        e: &Env,
        client: &Rc<FakeClient>,
        runner: Rc<dyn Runner>,
        text: &str,
        o: &BuildOptions,
    ) -> Result<Value> {
        let result = crate::util::capture_logs(|| build_collection(&e.settings, client.clone(), runner, text, o)).0;
        result.map(|r| serde_json::to_value(r).unwrap())
    }

    fn run_build(e: &Env, text: &str, o: &BuildOptions) -> (Rc<FakeClient>, Result<Value>) {
        let client = Rc::new(FakeClient::default());
        let result = build_with(e, &client, fake_plox(), text, o);
        (client, result)
    }

    fn archive(files: &'static [(&'static str, &'static str)]) -> crate::testutil::DownloadFn {
        Box::new(move |_url: &str, dest: &Path| fs::write(dest, zip_bytes(files)).unwrap())
    }

    fn client_with(download: crate::testutil::DownloadFn) -> Rc<FakeClient> {
        let client = Rc::new(FakeClient::default());
        *client.download_fn.borrow_mut() = Some(download);
        client
    }

    fn quiet() -> Rc<dyn Runner> {
        Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())))
    }

    fn out(result: &impl Serialize) -> PathBuf {
        PathBuf::from(serde_json::to_value(result).unwrap()["output_dir"].as_str().unwrap())
    }

    fn read_words(path: &Path) -> Vec<String> {
        fs::read_to_string(path).unwrap().split_whitespace().map(String::from).collect()
    }

    fn sent_name(client: &FakeClient) -> Value {
        client.sent.borrow()[1].2["collection_manifest"]["info"]["name"].clone()
    }

    fn rglob(dir: &Path, ext: Option<&str>) -> Vec<String> {
        crate::util::walk_files(dir)
            .iter()
            .map(|p| file_name(p))
            .filter(|n| ext.is_none_or(|e| n.ends_with(e)))
            .collect()
    }

    #[test]
    fn direct_names() {
        assert_eq!(direct_name("https://gitlab.com/g/harvest-lights/-/package_files/5/download"), "harvest-lights");
        assert_eq!(direct_name("https://example.org/files/Thing-1.2.zip"), "Thing-1.2");
    }

    #[test]
    fn build_never_touches_the_real_moddata() {
        let e = env();
        touch(&e.settings.mods_dir.join("my-test-list/000 Mod/keep.txt"), b"mine"); // what `mwpipe run` installed
        run_build(&e, MOD1, &no_upload("My Test List")).1.unwrap();
        assert_eq!(rglob(&e.settings.mods_dir, None), ["keep.txt"]);
        assert!(!rglob(&e.settings.state_dir.join("builds/my-test-list/ModData"), Some(".esp")).is_empty());
    }

    #[test]
    fn collection_id_without_name_uses_recorded_name() {
        let e = env();
        run_build(&e, MOD1, &BuildOptions { summary: "s".into(), ..opts(Some("Vanilla Cut")) }).1.unwrap();
        let known: Value =
            serde_json::from_str(&fs::read_to_string(e.settings.state_dir.join("collections.json")).unwrap()).unwrap();
        assert_eq!(known["42"]["name"], "Vanilla Cut");
        let (client, second) = run_build(&e, MOD1, &BuildOptions { collection_id: Some("42".into()), ..opts(None) });
        assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("42"));
        assert!(second.unwrap()["output_dir"].as_str().unwrap().contains("vanilla-cut"));
    }

    #[test]
    fn collection_by_slug_url_or_revision() {
        let e = env();
        let by = |reference: &str, name: Option<&str>, text: &str| {
            run_build(&e, text, &BuildOptions { collection_id: Some(reference.into()), ..opts(name) })
        };
        for reference in ["qheyjt", "qheyjt@1", "https://www.nexusmods.com/games/morrowind/collections/qheyjt"] {
            let (client, result) = by(reference, None, MOD1);
            assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("77"), "{reference}"); // a new revision of the numeric ID
            assert_eq!(result.unwrap()["collection_id"], "77");
            assert_eq!(sent_name(&client), "Fetcher's Almanac");
        }
        let (client, _) = by("qheyjt", Some("Own Name"), MOD1);
        assert_eq!(sent_name(&client), "Own Name");
        assert!(by("nosuch", None, MOD1).1.unwrap_err().to_string().contains("Cannot find collection nosuch"));
        let err = by("qheyjt", None, "https://www.nexusmods.com/skyrim/mods/1\n").1.unwrap_err();
        assert!(err.to_string().contains("is for morrowind, but the mod list is for skyrim"), "{err}");
    }

    #[test]
    fn collection_id_unknown_needs_name() {
        let e = env();
        assert!(run_build(&e, MOD1, &BuildOptions { collection_id: Some("999".into()), ..opts(None) }).1.is_err());
    }

    #[test]
    fn name_is_not_clobbered_by_disabled_plugins() {
        let e = env();
        let (client, _) = run_build(&e, &format!("{MOD1}- some.esp\n"), &opts(Some("Real Name")));
        assert_eq!(sent_name(&client), "Real Name");
    }

    #[test]
    fn rerun_under_another_name_downloads_nothing() {
        let e = env();
        let (first, _) = run_build(&e, MOD1, &no_upload("First Name"));
        let (second, _) = run_build(&e, MOD1, &no_upload("Second Name"));
        assert_eq!(first.downloads.borrow().len(), 1);
        assert!(second.downloads.borrow().is_empty());
        assert_eq!(fs::read_dir(&e.settings.downloads_dir).unwrap().count(), 1);
    }

    #[test]
    fn lost_index_adopts_files_by_name_and_size() {
        let e = env();
        run_build(&e, MOD1, &no_upload("Some List")).1.unwrap();
        fs::remove_file(e.settings.cache_dir.join("archives.json")).unwrap();
        let (again, _) = run_build(&e, MOD1, &no_upload("Some List"));
        assert!(again.downloads.borrow().is_empty());
        assert_eq!(fs::read_dir(&e.settings.downloads_dir).unwrap().count(), 1);
    }

    #[test]
    fn direct_url_is_not_downloaded_twice() {
        let e = env();
        let text = "https://gitlab.example/g/proj/-/package_files/77/download\n";
        let (first, _) = run_build(&e, text, &no_upload("A List"));
        fs::remove_file(e.settings.cache_dir.join("archives.json")).unwrap();
        let (second, _) = run_build(&e, text, &no_upload("B List"));
        assert_eq!((first.downloads.borrow().len(), second.downloads.borrow().len()), (1, 0));
    }

    #[test]
    fn end_to_end() {
        let e = env();
        let (client, result) =
            run_build(&e, MOD12, &BuildOptions { summary: "s".into(), ..opts(Some("My Test List")) });
        let result = result.unwrap();
        assert_eq!(result["url"], "https://www.nexusmods.com/games/morrowind/collections/abc123");
        assert_eq!(result["status"], "draft");
        assert!(!e.settings.openmw_cfg.exists(), "the openmw.cfg of the user must not be touched");

        let sent = client.sent.borrow();
        let (upload, create) = (&sent[0], &sent[1]);
        assert_eq!(
            (upload.0.as_str(), upload.1.as_deref()),
            ("upload", Some(file_name(Path::new(result["bundle"].as_str().unwrap())).as_str()))
        );
        assert_eq!(upload.2, json!(true));
        let data = &create.2;
        assert_eq!(data["collection_schema_id"], 1);
        assert_eq!(data["adult_content"], true); // mod 2 is flagged adult
        let manifest = &data["collection_manifest"];
        assert_eq!(manifest["info"]["name"], "My Test List");
        assert_eq!(manifest["info"]["author"], "Tester");
        let names: Vec<&Value> = manifest["mods"].as_array().unwrap().iter().map(|m| &m["name"]).collect();
        assert_eq!(names, [&json!("Mod 1"), &json!("Mod 2")]); // list order is data order
        let src = &manifest["mods"][0]["source"];
        assert_eq!((&src["type"], &src["mod_id"], &src["file_id"]), (&json!("nexus"), &json!("1"), &json!("10")));
        assert_eq!(src["md5"].as_str().unwrap().len(), 32);

        let out = out(&result);
        let order = read_words(&out.join("load-order.txt"));
        assert_eq!(order, ["Morrowind.esm", "2-20.esp", "1-10.esp"]); // the fake plox reversed the plugins
        let bundle: Value = serde_json::from_str(&fs::read_to_string(out.join("collection.json")).unwrap()).unwrap();
        let listed: Vec<&str> =
            bundle["loadOrder"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(listed, order);

        // The collection.json of the bundle is what `mwpipe run` reads back: ids and load order stay.
        let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
        assert_eq!(coll.plugin_order().unwrap(), order);
        assert_eq!(coll.mods.iter().map(|m| m.key()).collect::<Vec<_>>(), ["1-10", "2-20"]);
    }

    #[test]
    fn variant_folders_are_installed_and_recorded() {
        let e = env();
        let files = &[("00 Core/core.esp", "c"), ("01 Alt/alt.esp", "a"), ("02 Patch/patch.esp", "p")];
        // the picks come after the URL line they belong to, and need not be next to it
        let text = "https://www.nexusmods.com/morrowind/mods/1\n- nothing.esp\n\
                    + https://www.nexusmods.com/morrowind/mods/1 | 00 Core\n+ https://www.nexusmods.com/morrowind/mods/1 | 02 patch\n";
        let mut results = Vec::new();
        for _ in 0..2 {
            // the second time, the unchanged mod is not installed again, but it is still listed
            let client = client_with(archive(files));
            let (result, logs) = crate::util::capture_logs(|| {
                build_collection(&e.settings, client, quiet(), text, &no_upload("Variants"))
            });
            let output: Vec<String> = logs.into_iter().map(|(_, l)| l).collect();
            let output = output.join("\n");
            assert!(
                output.contains("+ https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | <folder>"),
                "{output}"
            );
            for line in ["[x] 00 Core", "[ ] 01 Alt", "[x] 02 Patch"] {
                assert!(output.contains(line), "{line}");
            }
            results.push(result.unwrap());
        }
        let out = out(&results[0]);
        let mut names = read_words(&out.join("load-order.txt"))[1..].to_vec();
        names.sort();
        assert_eq!(names, ["core.esp", "patch.esp"]); // alt.esp was not installed
        // The choice is in the bundle, so that `mwpipe run` does it again, and overrides.json can still win.
        let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
        assert_eq!(coll.mods[0].data_override(), ["00 Core", "02 patch"]);
        let coll = Collection::load(
            &out.join("collection.json"),
            &serde_json::from_value(json!({"mods": {"1-10": {"data": ["01 Alt"]}}})).unwrap(),
            false,
        )
        .unwrap();
        assert_eq!(coll.mods[0].data_override(), ["01 Alt"]);
    }

    #[test]
    fn picks_for_several_files_of_one_mod() {
        let e = env();
        let variants = || -> crate::testutil::DownloadFn {
            Box::new(|url: &str, dest: &Path| {
                let stem = split_ext(&file_name(Path::new(url))).0.to_string();
                let (a, b) = (format!("00 {stem}/a.esp"), format!("01 {stem}/b.esp"));
                fs::write(dest, zip_bytes(&[(a.as_str(), "a"), (b.as_str(), "b")])).unwrap();
            })
        };
        // mod 1 is listed twice: the primary file (id 10, no file_id on the line) and file 11
        let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/1?file_id=11\n\
                    + https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | 01 1-10\n\
                    + https://www.nexusmods.com/morrowind/mods/1?file_id=11 | 00 1-11\n";
        let result = build_with(&e, &client_with(variants()), quiet(), text, &no_upload("Two Files")).unwrap();
        let coll = Collection::load(&out(&result).join("collection.json"), &Overrides::default(), false).unwrap();
        let data: BTreeMap<String, Vec<String>> =
            coll.mods.iter().map(|m| (m.key(), m.data_override().to_vec())).collect();
        let expected = [("1-10".to_string(), vec!["01 1-10".to_string()]), ("1-11".into(), vec!["00 1-11".into()])];
        assert_eq!(data, BTreeMap::from(expected));
        // a file id that the list does not have
        let bad = format!("{text}+ https://www.nexusmods.com/morrowind/mods/1?file_id=12 | x\n");
        let err = build_with(&e, &client_with(variants()), quiet(), &bad, &no_upload("Two Files")).unwrap_err();
        assert!(err.to_string().contains("file 12"), "{err}");
    }

    #[test]
    fn fomod_choices_are_applied_and_recorded() {
        let e = env();
        const XML: &str = r#"<config><installSteps><installStep name="Main"><optionalFileGroups>
            <group name="Pick" type="SelectExactlyOne"><plugins>
              <plugin name="A"><files><file source="a.esp"/></files></plugin>
              <plugin name="B"><files><file source="b.esp"/></files></plugin>
            </plugins></group></optionalFileGroups></installStep></installSteps></config>"#;
        let client = client_with(archive(&[("fomod/ModuleConfig.xml", XML), ("a.esp", "a"), ("b.esp", "b")]));
        let text = "+ https://www.nexusmods.com/morrowind/mods/1 | Main > Pick > B\nhttps://www.nexusmods.com/morrowind/mods/1\n";
        let (result, logs) =
            crate::util::capture_logs(|| build_collection(&e.settings, client, quiet(), text, &no_upload("Fomod")));
        let output: Vec<String> = logs.into_iter().map(|(_, l)| l).collect();
        let output = output.join("\n");
        assert!(output.contains("[ ] Main > Pick > A"));
        assert!(output.contains("[x] Main > Pick > B"));
        assert!(
            output
                .contains("+ https://www.nexusmods.com/morrowind/mods/1?tab=files&file_id=10 | Step > Group > Option")
        );
        let out = out(&result.unwrap());
        assert_eq!(read_words(&out.join("load-order.txt")), ["Morrowind.esm", "b.esp"]);
        let bundle: Value = serde_json::from_str(&fs::read_to_string(out.join("collection.json")).unwrap()).unwrap();
        assert_eq!(
            bundle["mods"][0]["choices"],
            json!({"type": "fomod", "options": [{"name": "Main", "groups": [{"name": "Pick", "choices": [{"name": "B"}]}]}]})
        );
    }

    #[test]
    fn disabled_plugin_is_left_out_everywhere() {
        let e = env();
        let client = client_with(archive(&[("Data Files/a.esp", "a"), ("Data Files/a (louder).esp", "b")]));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let seen2 = seen.clone();
        let runner: Rc<dyn Runner> = Rc::new(FnRunner::new(move |_: &[String], cfg: &Path, _: &Path| {
            seen2.borrow_mut().push(fs::read_to_string(cfg).unwrap());
            Ok(())
        }));
        let text = "https://www.nexusmods.com/morrowind/mods/1\n- a (louder).esp\n- typo.esp\n";
        let (result, logs) =
            crate::util::capture_logs(|| build_collection(&e.settings, client, runner, text, &no_upload("Either Or")));
        assert!(seen.borrow()[0].contains("a.esp"));
        assert!(!seen.borrow()[0].contains("louder")); // plox never saw the alternative, so it reports no conflict
        assert!(logs.iter().any(|(level, l)| *level == log::Level::Warn && l.contains("typo.esp")));
        let out = out(&result.unwrap());
        assert_eq!(fs::read_to_string(out.join("load-order.txt")).unwrap(), "Morrowind.esm\na.esp\n");
        let coll = Collection::load(&out.join("collection.json"), &Overrides::default(), false).unwrap();
        assert_eq!(coll.plugin_order().unwrap(), ["Morrowind.esm", "a.esp"]);
        assert!(coll.disabled_plugins().contains("a (louder).esp"));
    }

    #[test]
    fn install_puts_the_list_into_the_real_setup() {
        let e = env();
        let steps = vec![Step::Download, Step::Install, Step::Configure, Step::Sort];
        let (client, result) =
            run_build(&e, MOD12, &BuildOptions { install_steps: Some(steps), ..opts(Some("Test List")) });
        let result = result.unwrap();
        assert!(client.sent.borrow().is_empty(), "--install must not upload");
        assert_eq!(result["installed"], json!(e.settings.mods_dir.join("test-list")));
        let current: Value =
            serde_json::from_str(&fs::read_to_string(e.settings.state_dir.join("current.json")).unwrap()).unwrap();
        assert_eq!((&current["name"], &current["dir"]), (&json!("Test List"), &json!("collections/modlist-test-list")));
        assert_eq!(
            fs::read_to_string(e.settings.state_dir.join("collections/modlist-test-list/collection.json")).unwrap(),
            fs::read_to_string(out(&result).join("collection.json")).unwrap()
        );
        let mut installed = rglob(&e.settings.mods_dir.join("test-list"), Some(".esp"));
        installed.sort();
        assert_eq!(installed, ["1-10.esp", "2-20.esp"]);
        let cfg = fs::read_to_string(&e.settings.openmw_cfg).unwrap();
        let content: Vec<&str> = cfg.lines().filter_map(|l| l.strip_prefix("content=")).collect();
        assert_eq!(content, ["Morrowind.esm", "2-20.esp", "1-10.esp"]); // the plox order of the build is kept
    }

    #[test]
    fn no_upload_and_new_revision() {
        let e = env();
        let (client, result) = run_build(&e, MOD1, &no_upload("Another List"));
        assert!(client.sent.borrow().is_empty());
        assert!(result.unwrap().get("url").is_none());
        let (client, result) =
            run_build(&e, MOD1, &BuildOptions { collection_id: Some("42".into()), ..opts(Some("Another List")) });
        assert_eq!(client.sent.borrow()[1].1.as_deref(), Some("42"));
        assert!(result.unwrap().get("url").is_none());
    }

    #[test]
    fn direct_mod_and_cached_rerun() {
        let e = env();
        let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://gitlab.com/modding-openmw/some-tool/-/package_files/99/download\n";
        let (client, result) = run_build(&e, text, &opts(Some("With Direct")));
        result.unwrap();
        let mods = client.sent.borrow()[1].2["collection_manifest"]["mods"].clone();
        assert_eq!(mods[1]["source"]["type"], "direct");
        assert_eq!(mods[1]["name"], "some-tool");
        assert!(mods[1]["source"]["logical_filename"].as_str().unwrap().ends_with(".zip")); // found from the content
        let client = client_with(Box::new(|_: &str, _: &Path| panic!("must use the cache")));
        build_with(&e, &client, quiet(), text, &no_upload("With Direct")).unwrap();
    }

    #[test]
    fn unresolvable_mod() {
        let e = env();
        let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/4\n";
        let err = run_build(&e, text, &opts(Some("Broken List"))).1.unwrap_err();
        assert!(err.to_string().contains("mods/4"), "{err}");
        let result = run_build(&e, text, &BuildOptions { allow_missing: true, ..opts(Some("Broken List")) }).1.unwrap();
        assert_eq!(result["mods"], 1);
    }

    #[test]
    fn name_limits() {
        let e = env();
        for bad in ["ab".to_string(), "x".repeat(37)] {
            assert!(run_build(&e, MOD1, &opts(Some(&bad))).1.is_err());
        }
    }

    #[test]
    fn build_keeps_only_plugin_files() {
        let e = env();
        let files = &[
            ("Data Files/a.esp", "a"),
            ("Data Files/readme.txt", "x"),
            ("Data Files/textures/t.dds", "t"),
            ("Data Files/meshes/sub/m.nif", "m"),
        ];
        for _ in 0..2 {
            // rebuild: the skip path must also keep only the plugins
            build_with(&e, &client_with(archive(files)), quiet(), MOD1, &no_upload("Slim List")).unwrap();
        }
        let mut found = rglob(&e.settings.mods_dir, None);
        found.extend(rglob(&e.settings.state_dir.join("builds/slim-list/ModData"), None));
        assert_eq!(found, ["a.esp"]);
    }

    fn hint_files() -> Vec<Value> {
        vec![
            json!({"file_id": 10, "name": "BH_FIX", "category_name": "MAIN"}),
            json!({"file_id": 11, "name": "Textures", "category_name": "OPTIONAL"}),
            json!({"file_id": 12, "name": "Meshes", "category_name": "OPTIONAL"}),
            json!({"file_id": 9, "name": "Old", "category_name": "OLD_VERSION"}),
            json!({"file_id": 8, "name": "Update", "category_name": "UPDATE"}),
        ]
    }

    fn hints(text: &str, files: Vec<Value>) -> Vec<String> {
        let client = FakeClient::default();
        *client.files.borrow_mut() = files.into_iter().map(|f| serde_json::from_value(f).unwrap()).collect();
        let entries = parse_mod_list(text).unwrap().entries;
        let (result, logs) = crate::util::capture_logs(|| resolve(&client, &entries, false));
        result.unwrap();
        logs.into_iter().map(|(_, l)| l).filter(|l| l.contains("no file_id given")).collect()
    }

    #[test]
    fn hint_lists_the_current_files() {
        let hint = hints(MOD1, hint_files()).remove(0);
        for part in ["Mod 1 (mod 1):", "primary file BH_FIX (10)", "3 files", "Meshes (12)"] {
            assert!(hint.contains(part), "{part}: {hint}");
        }
        assert!(!hint.contains("Old"));
    }

    #[test]
    fn same_display_name_is_told_apart_and_long_lists_are_cut() {
        let mut files: Vec<Value> = (0..8)
            .map(|i| json!({"file_id": 20 + i, "name": "Icons", "file_name": format!("icons-{i}.7z"), "category_name": "MAIN"}))
            .collect();
        let mut extra = hint_files()[0].clone();
        extra["file_id"] = json!(99);
        files.push(extra);
        let hint = hints(MOD1, files).remove(0);
        assert!(hint.contains("Icons [icons-0.7z] (20)"));
        assert!(hint.contains("Icons [icons-5.7z] (25)"));
        assert!(!hint.contains("icons-6"));
        assert!(hint.contains(", and 3 more. Add ?file_id=N"), "{hint}");
        assert!(!hint.contains("..."));
    }

    #[test]
    fn no_hint_when_pinned_or_single_file() {
        let files = hint_files();
        let single = vec![files[0].clone(), files[3].clone(), files[4].clone()];
        for (text, files) in
            [("https://www.nexusmods.com/morrowind/mods/1?file_id=10\n", files.clone()), (MOD1, single), (MOD1, vec![])]
        {
            assert!(hints(text, files).is_empty(), "{text}");
        }
    }

    #[test]
    fn zip_bundle_roundtrip() {
        let dir = tmp();
        let out = dir.path();
        touch(&out.join("collection.json"), br#"{"mods": []}"#);
        let bundle = make_bundle_with(out, None).unwrap();
        assert_eq!(file_name(&bundle), "collection.zip");
        crate::archives::extract_with(
            &bundle,
            &out.join("x"),
            crate::archives::DEFAULT_LIMIT,
            &[],
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(out.join("x/collection.json")).unwrap(), r#"{"mods": []}"#);
    }

    #[test]
    fn seven_zip_command() {
        let dir = tmp();
        let out = dir.path().join("out");
        touch(&out.join("collection.json"), b"{}");
        let script = touch(&dir.path().join("bin/7z"), b"#!/bin/sh\necho \"$PWD $*\" > ../args.txt\n");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let bundle = make_bundle_with(&out, Some(script)).unwrap();
        assert_eq!(file_name(&bundle), "collection.7z");
        let args = fs::read_to_string(dir.path().join("args.txt")).unwrap();
        assert_eq!(args.trim(), format!("{} a -t7z -bso0 -bsp0 collection.7z collection.json", out.display()));
    }
}
