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

mod manifest;
mod resolve;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::bail;
use crate::collection::{Choice, ChoiceGroup, ChoiceStep, Choices, ModOverrides, Overrides};
use crate::downloads::DownloadCache;
use crate::json::Id;
use crate::modlist::{FomodOption, ModEntry, ModList, parse_mod_list};
use crate::nexus::{CollectionData, FileId, Nexus, parse_collection_ref};
use crate::pipeline::{
    BASE_MASTERS, Current, Options, SortMode, Step, Workspace, collection_dir_name, plugins_by_name, run_collection,
};
use crate::settings::Settings;
use crate::tools::Runner;
use crate::util::{Context, Reports, Result, file_name, load_json_or_default, save_json};

use manifest::{Info, make_bundle, v3_manifest, vortex_manifest};
use resolve::{apply_picks, fetch_archives, resolve};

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
    pub file_id: Option<FileId>,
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

    /// The mod ID and the file ID with `sep` between them ("5-7"), or only the mod ID if there is no file ID.
    /// None for a mod that is not on Nexus.
    fn nexus_ids(&self, sep: char) -> Option<String> {
        let mod_id = self.entry.mod_id?;
        Some(self.file_id.map_or_else(|| mod_id.to_string(), |file_id| format!("{mod_id}{sep}{file_id}")))
    }

    /// The key that collection::Mod uses to find the overrides of this mod (`collection::Mod::key`).
    pub fn override_key(&self) -> String {
        self.nexus_ids('-').unwrap_or_else(|| self.name.clone())
    }

    fn cache_key(&self) -> String {
        match (self.entry.game.as_deref(), self.nexus_ids('/')) {
            (Some(game), Some(ids)) => format!("{game}/{ids}"),
            (None, Some(ids)) => ids,
            (_, None) => self.entry.url.clone(),
        }
    }

    fn archive_name(&self) -> String {
        self.archive.as_deref().map(file_name).unwrap_or_default()
    }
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

fn known_collections_file(settings: &Settings) -> PathBuf {
    settings.state_dir.join("collections.json")
}

/// The name of an existing collection, from the Nexus API or from an earlier run.
fn known_collection_name(settings: &Settings, client: &dyn Nexus, game: &str, reference: &str) -> Result<String> {
    let mut known: KnownCollections = load_json_or_default(&known_collections_file(settings))?;
    let name = client
        .collection_name(game, reference)
        .filter(|n| !n.is_empty())
        .or_else(|| known.remove(reference).and_then(|r| r.name));
    let Some(name) = name else {
        bail!(
            "Cannot find the name of collection {reference:?}. Use --name one time. mwpipe then remembers it. \
             Or give the slug or the URL of the collection to --collection."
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
    let name = info.name.as_deref().map_or_else(|| "no name".to_string(), |n| format!("{n:?}"));
    let revision = info.revision.map_or_else(|| "no revision".to_string(), |r| format!("revision {r}"));
    log::info!("collection {} ({name}, {revision}) has the ID {}", info.slug, info.id);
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

/// Install a built collection.json into the real setup of the user, as `mwpipe run` installs a fetched collection.
///
/// The file becomes the current collection. Thus a later `mwpipe run` without a collection uses it again.
#[allow(clippy::too_many_arguments)] // the handles of the pipeline, and the build
fn install_build(
    settings: &Settings,
    client: &Rc<dyn Nexus>,
    runner: &Rc<dyn Runner>,
    reports: &mut Reports,
    manifest: &Path,
    mut current: Current,
    steps: &[Step],
    options: &Options,
) -> Result<()> {
    let target = settings.state_dir.join("collections").join(format!("modlist-{}", current.slug));
    fs::create_dir_all(&target).ctx(&target)?;
    fs::copy(manifest, target.join("collection.json")).ctx(manifest)?;
    current.dir = target.strip_prefix(&settings.state_dir).unwrap_or(&target).to_path_buf();
    run_collection(settings.clone(), options.clone(), client.clone(), runner.clone(), reports, &current, steps)?;
    Ok(())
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

/// The name of the collection, and the numeric ID of an existing collection (from --name and --collection).
fn name_and_id(
    settings: &Settings,
    client: &dyn Nexus,
    game: &str,
    opts: &BuildOptions,
) -> Result<(String, Option<String>)> {
    let mut name = opts.name.clone().filter(|n| !n.is_empty());
    let mut collection_id = opts.collection_id.clone().filter(|c| !c.is_empty());
    if let Some(reference) = &collection_id {
        // a slug or URL becomes the numeric ID that the upload needs
        let (id, found_name) = resolve_collection_id(client, game, reference)?;
        collection_id = Some(id);
        name = name.or(found_name.filter(|n| !n.is_empty()));
    }
    if let (None, Some(id)) = (&name, &collection_id) {
        // a new revision keeps the name of the collection
        name = Some(known_collection_name(settings, client, game, id)?);
    }
    let Some(name) = name else {
        bail!("Use --name (or --collection, to use the name of an existing collection).");
    };
    let length = name.chars().count();
    if !(NAME_LIMITS.0..=NAME_LIMITS.1).contains(&length) {
        bail!("The collection name must have {} to {} characters: {name:?}", NAME_LIMITS.0, NAME_LIMITS.1);
    }
    Ok((name, collection_id))
}

/// The settings of the private pipeline in `build_dir`, with an overrides.json from the mod list. The
/// overrides.json of the user is not used.
fn scratch_settings(settings: &Settings, build_dir: &Path, parsed: &ModList, mods: &[ListedMod]) -> Result<Settings> {
    let chosen = mods
        .iter()
        .filter(|m| !m.data.is_empty())
        .map(|m| (m.override_key(), ModOverrides { data: Some(m.data.clone()), ..ModOverrides::default() }))
        .collect();
    let overrides = Overrides {
        disable: parsed.disabled.clone(),
        plox_rules: parsed.rules.clone(),
        mods: chosen,
        ..Overrides::default()
    };
    save_json(&build_dir.join("overrides.json"), &overrides)?;
    Ok(Settings {
        openmw_cfg: build_dir.join("openmw.cfg"),
        state_dir: build_dir.to_path_buf(),
        mods_dir: build_dir.join("ModData"),
        generated_dir: build_dir.join("Generated"),
        overrides_file: build_dir.join("overrides.json"),
        dry_run: false,
        ..settings.clone()
    })
}

/// The information of the collection page: the author (the user of the API key), the name and the texts.
fn collection_info(client: &dyn Nexus, opts: &BuildOptions, name: &str, game: &str, mod_count: usize) -> Result<Info> {
    let user = client.user()?;
    let author_url = match user.user_id.filter(Id::is_set) {
        Some(id) => format!("https://www.nexusmods.com/users/{id}"),
        None => String::new(),
    };
    let description = if opts.description.is_empty() {
        format!("{mod_count} mods for OpenMW, assembled with mwpipe. Plugins are sorted with plox.")
    } else {
        opts.description.clone()
    };
    Ok(vec![
        ("author", user.name.unwrap_or_else(|| "unknown".to_string())),
        ("author_url", author_url),
        ("name", name.to_string()),
        ("summary", opts.summary.clone()),
        ("description", description),
        ("domain_name", game.to_string()),
    ])
}

/// The load order (content= of openmw.cfg) after the sort with plox. Warn about each disabled plugin that no mod
/// has. The base masters stay in the order, because a rule can put a plugin before Bloodmoon.esm.
fn sorted_load_order(ws: &Workspace, disabled: &[String]) -> Result<Vec<String>> {
    let cfg = ws.load_cfg()?;
    let present = plugins_by_name(&cfg.data);
    for plugin in disabled {
        if !present.contains_key(&plugin.to_lowercase()) {
            log::warn!("'- {plugin}' does not match a plugin of the listed mods (check the spelling)");
        }
    }
    Ok(cfg.content)
}

/// Build a collection from a mod list. Then upload it, or (with install_steps) install it into the real setup.
#[allow(clippy::needless_pass_by_value)] // the caller gives its handles to the build
pub fn build_collection(
    settings: &Settings,
    client: Rc<dyn Nexus>,
    runner: Rc<dyn Runner>,
    reports: &mut Reports,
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
    let (name, collection_id) = name_and_id(settings, client.as_ref(), &game, opts)?;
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
    let scratch = scratch_settings(settings, &build_dir, &parsed, &mods)?;
    let scratch_options =
        Options { sort_mode: SortMode::Plox, plugins_only: true, show_options: true, ..Options::default() };
    scratch.ensure_dirs()?;
    Workspace::new(scratch.clone(), scratch_options.clone())?.check_morrowind_data()?; // before the downloads: the load order needs Morrowind.esm
    fs::create_dir_all(&out_dir).ctx(&out_dir)?;

    log::info!("== download ==");
    fetch_archives(
        &mut DownloadCache::new(&scratch),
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
    log::info!("== install, configure, sort (plox) ==");
    let ws = run_collection(
        scratch,
        scratch_options,
        client.clone(),
        runner.clone(),
        reports,
        &Current { dir: PathBuf::from("draft"), ..current.clone() },
        &[Step::Install, Step::Configure, Step::Sort],
    )?;
    let load_order = sorted_load_order(&ws, &parsed.disabled)?;
    let base: HashSet<String> = BASE_MASTERS.iter().map(|m| m.to_lowercase()).collect();
    let plugin_count = load_order.iter().filter(|c| !base.contains(&c.to_lowercase())).count();
    log::info!("plox load order: {plugin_count} plugins");

    let info = collection_info(client.as_ref(), opts, &name, &game, mods.len())?;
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
            reports,
            &out_dir.join("collection.json"),
            current,
            steps,
            &opts.pipeline_options,
        )?;
        result.installed = Some(settings.mods_dir.join(&slug));
        return Ok(result);
    }
    if opts.no_upload || settings.dry_run {
        let reason = if opts.no_upload { "--no-upload" } else { "[dry-run]" };
        log::info!("{reason}: mwpipe did not send anything. The files are in {}", out_dir.display());
        return Ok(result);
    }

    log::info!("== upload ==");
    upload(settings, client.as_ref(), &collection_data, collection_id, name, &game, result)
}

/// Upload the bundle of `result` as a new collection, or as a new revision of `collection_id`. Record the
/// collection in collections.json of the state directory.
fn upload(
    settings: &Settings,
    client: &dyn Nexus,
    collection_data: &CollectionData,
    collection_id: Option<String>,
    name: String,
    game: &str,
    mut result: BuildResult,
) -> Result<BuildResult> {
    let upload_id = client.upload_file(&result.bundle, &file_name(&result.bundle))?;
    let created = client.create_collection(&upload_id, collection_data, collection_id.as_deref())?;
    let known_file = known_collections_file(settings);
    let mut known: KnownCollections = load_json_or_default(&known_file)?;
    let Some(created_id) = created.id.as_ref().map(ToString::to_string) else {
        bail!("Nexus gave no ID for the new collection. Look at your collections on Nexus.");
    };
    let record = KnownCollection { name: Some(name), slug: created.slug.clone(), game: Some(game.to_string()) };
    known.insert(created_id.clone(), record);
    save_json(&known_file, &known)?;
    if collection_id.is_none() {
        result.url =
            created.slug.as_deref().map(|slug| format!("https://www.nexusmods.com/games/{game}/collections/{slug}"));
    }
    result.collection_id = Some(collection_id.unwrap_or(created_id));
    result.revision = created.revision_number;
    result.status = created.revision_status;
    Ok(result)
}
