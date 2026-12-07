//! The pipeline steps. Each step is idempotent. Each step stores its results in Settings.state_dir
//! (downloads and hashes in Settings.cache_dir, editable files in Settings.config_dir).
//!
//! ```text
//!   fetch       collection URL/nxm/slug -> collection.json
//!   download    every mod archive through the Premium API (the step uses the files that are in the downloads cache already)
//!   install     extract archives into ModData/<collection-name-slug>/, one data folder per mod
//!   configure   rewrite data=, fallback-archive=, content=, groundcover= (+ fallback= if missing)
//!   clean       (optional) tes3cmd clean on the collection plugins
//!   sort        keep the load order of the collection, or sort with plox (see Pipeline::sort)
//!   delta       delta_plugin merge  -> Generated/delta-merged.omwaddon
//!   groundcover GOCoverify          -> Generated/deleted_groundcover.omwaddon, groundcover.omwaddon, meshes/
//!   lightfix    Lumenaire           -> Generated/Lumenaire.omwaddon
//!   textures    report textures that meshes use and no data folder or BSA provides (read-only, optional: --check-textures)
//! ```

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use clap::ValueEnum;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::archives::extract;
use crate::bail;
use crate::collection::{Collection, Mod, Overrides, SourceKind, mod_count};
use crate::install::{install_mod, is_plugin, lowercase_textures, prune_to_plugins};
use crate::nexus::{CollectionArchive, CollectionRef, Nexus, filename_from_url};
use crate::openmw_cfg::{OpenMWConfig, dedupe, import_ini_fallbacks};
use crate::settings::Settings;
use crate::textures::{report as report_textures, scan_missing_textures};
use crate::tools::{self, Runner, SystemRunner};
use crate::util::{
    Context, Error, Result, decode_cp1252, ext_lower, file_name, hex, is_inside, load_json, load_json_or_default,
    md5sum, py_json, save_json, sorted_dir, split_ext, walk_files,
};

/// A step of the pipeline. `run` calls the steps in the order of this list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Step {
    Fetch,
    Download,
    Install,
    Configure,
    Clean,
    Sort,
    Delta,
    Groundcover,
    Lightfix,
    Textures,
}

impl Step {
    pub const ALL: [Step; 10] = [
        Step::Fetch,
        Step::Download,
        Step::Install,
        Step::Configure,
        Step::Clean,
        Step::Sort,
        Step::Delta,
        Step::Groundcover,
        Step::Lightfix,
        Step::Textures,
    ];
    pub const POSTPROCESS: [Step; 4] = [Step::Sort, Step::Delta, Step::Groundcover, Step::Lightfix];

    pub fn name(self) -> &'static str {
        match self {
            Step::Fetch => "fetch",
            Step::Download => "download",
            Step::Install => "install",
            Step::Configure => "configure",
            Step::Clean => "clean",
            Step::Sort => "sort",
            Step::Delta => "delta",
            Step::Groundcover => "groundcover",
            Step::Lightfix => "lightfix",
            Step::Textures => "textures",
        }
    }
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Step {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<Self, String> {
        Step::ALL.into_iter().find(|s| s.name() == text).ok_or_else(|| format!("unknown step: {text}"))
    }
}

/// How the `sort` step sets the plugin order (see `Pipeline::sort`).
// The variants have no doc comments: clap would show them in --help.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SortMode {
    #[default]
    Auto,
    Collection,
    Plox,
}
pub const BASE_MASTERS: &[&str] = &["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm"];
const BASE_ARCHIVES: &[&str] = &["Morrowind.bsa", "Tribunal.bsa", "Bloodmoon.bsa"];
pub const LUMENAIRE_DEFAULTS: &str = include_str!("../data/lumenaire.toml");

/// The steps of `run` without options: every step but clean and textures.
pub fn default_steps() -> Vec<Step> {
    Step::ALL.into_iter().filter(|s| !matches!(s, Step::Clean | Step::Textures)).collect()
}

/// The collection that the pipeline works on (state/current.json).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Current {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub game: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub name: String,
    /// The folder of collection.json, relative to the state directory (an absolute path also works).
    #[serde(default)]
    pub dir: PathBuf,
    /// True for a collection that build-collection made from a mod list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub modlist: bool,
}

/// An installed mod in the install manifest.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Installed {
    pub name: String,
    /// The spec hash: a new hash installs the mod again.
    pub spec: String,
    /// The data folders of the mod.
    pub roots: Vec<PathBuf>,
    /// The choices that the archive offers (show_options).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// The install manifest (state/manifest.json): the installed mods by mod key, and the data order.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Manifest {
    #[serde(rename = "_order", default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<PathBuf>>,
    #[serde(flatten)]
    pub mods: BTreeMap<String, Installed>,
}

/// The MD5 cache: archive name -> (size, mtime, MD5).
/// A file that `dedupe_downloads` removed (or would remove), and the identical file that it kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    pub removed: PathBuf,
    pub kept: PathBuf,
}

type Md5Cache = BTreeMap<String, CachedMd5>;

/// An entry of the MD5 cache. The file stores it as the array `[size, mtime, md5]`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(from = "(u64, f64, String)", into = "(u64, f64, String)")]
struct CachedMd5 {
    size: u64,
    mtime: f64,
    md5: String,
}

impl From<(u64, f64, String)> for CachedMd5 {
    fn from((size, mtime, md5): (u64, f64, String)) -> Self {
        CachedMd5 { size, mtime, md5 }
    }
}

impl From<CachedMd5> for (u64, f64, String) {
    fn from(entry: CachedMd5) -> Self {
        (entry.size, entry.mtime, entry.md5)
    }
}

/// Directory name for a collection in ModData: its name in lower case. Each run of other characters changes to '-'.
pub fn collection_dir_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() { "collection".to_string() } else { out.to_string() }
}

/// The options of a pipeline (from the command line).
#[derive(Debug, Clone)]
pub struct Options {
    pub include_optional: bool,
    pub allow_missing: bool,
    pub lowercase_dds: bool,
    pub sort_mode: SortMode,
    pub delta_skip: Vec<String>,
    pub enlightened_flames: bool,
    pub plugins_only: bool, // keep only plugin files of installed mods (build-collection's private copy)
    pub show_options: bool, // log the FOMOD options and data folders each archive offers
}

impl Default for Options {
    fn default() -> Self {
        Options {
            include_optional: false,
            allow_missing: false,
            lowercase_dds: false,
            sort_mode: SortMode::Auto,
            delta_skip: ["Cell", "Dialogue", "DialogueInfo"].map(String::from).to_vec(),
            enlightened_flames: false,
            plugins_only: false,
            show_options: false,
        }
    }
}

pub type ClientFactory = Box<dyn Fn() -> Result<Rc<dyn Nexus>>>;

/// Lower-case plugin name -> file, in data order (OpenMW rule: later data directories have priority).
pub type Plugins = IndexMap<String, PathBuf>;

/// Runs the pipeline steps. `run` calls the steps in the order of `Step::ALL`.
pub struct Pipeline {
    pub settings: Settings,
    pub options: Options,
    client_factory: Option<ClientFactory>,
    client: Option<Rc<dyn Nexus>>, // made by client_factory on first use
    runner: Rc<dyn Runner>,
    pub overrides: Overrides,
    pub current_file: PathBuf,
    pub manifest_file: PathBuf,
    md5_cache_file: PathBuf,
    md5_cache: Option<Md5Cache>,                  // loaded on first use
    md5_index: Option<BTreeMap<String, PathBuf>>, // md5 -> archive in downloads_dir, rebuilt lazily
}

impl Pipeline {
    pub fn new(settings: Settings, options: Options) -> Result<Self> {
        Ok(Pipeline {
            overrides: load_json_or_default(&settings.overrides_file)?,
            current_file: settings.state_dir.join("current.json"),
            manifest_file: settings.state_dir.join("manifest.json"),
            md5_cache_file: settings.cache_dir.join("md5-cache.json"),
            settings,
            options,
            client_factory: None,
            client: None,
            runner: Rc::new(SystemRunner),
            md5_cache: None,
            md5_index: None,
        })
    }

    pub fn with_client(mut self, factory: ClientFactory) -> Self {
        self.client_factory = Some(factory);
        self
    }

    pub fn with_runner(mut self, runner: Rc<dyn Runner>) -> Self {
        self.runner = runner;
        self
    }

    // -- helpers -----------------------------------------------------------------------------------

    fn client(&mut self) -> Result<Rc<dyn Nexus>> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let Some(factory) = &self.client_factory else {
            bail!("This step needs the Nexus API, but no key is configured.");
        };
        Ok(self.client.insert(factory()?).clone())
    }

    pub fn current(&self) -> Result<Current> {
        match load_json(&self.current_file)? {
            Some(current) => Ok(current),
            None => bail!("No collection is fetched yet. Run the 'fetch' step with a collection URL."),
        }
    }

    fn collection_dir(&self) -> Result<PathBuf> {
        // stored relative to state_dir; absolute also works
        Ok(self.settings.state_dir.join(self.current()?.dir))
    }

    pub fn collection(&self) -> Result<Collection> {
        Collection::load(
            &self.collection_dir()?.join("collection.json"),
            &self.overrides,
            self.options.include_optional,
        )
    }

    /// The archives in the downloads directory, sorted, without unfinished downloads.
    fn download_files(&self) -> Vec<PathBuf> {
        sorted_dir(&self.settings.downloads_dir)
            .into_iter()
            .filter(|f| f.is_file() && ext_lower(f) != ".part")
            .collect()
    }

    /// Remove identical archives from the downloads directory.
    ///
    /// Return the duplicates. The code keeps the shortest name. If you give `only`, the code compares
    /// only that file, and removes it if a twin exists. This method obeys --dry-run.
    pub fn dedupe_downloads(&mut self, only: Option<&Path>) -> Result<Vec<Duplicate>> {
        let mut by_size: IndexMap<u64, Vec<PathBuf>> = IndexMap::new();
        for f in self.download_files() {
            by_size.entry(fs::metadata(&f).ctx(&f)?.len()).or_default().push(f);
        }
        let shortest = |files: &mut dyn Iterator<Item = &PathBuf>| {
            files.min_by_key(|f| (file_name(f).len(), file_name(f))).cloned().expect("a group has files")
        };
        let mut merged = Vec::new();
        for files in by_size.values() {
            if files.len() < 2 || only.is_some_and(|o| !files.iter().any(|f| f == o)) {
                continue;
            }
            let mut by_md5: IndexMap<String, Vec<PathBuf>> = IndexMap::new();
            for f in files {
                by_md5.entry(self.md5(f)?).or_default().push(f.clone());
            }
            for group in by_md5.values() {
                if group.len() < 2 || only.is_some_and(|o| !group.iter().any(|f| f == o)) {
                    continue;
                }
                let (keep, drop) = match only {
                    Some(only) => (shortest(&mut group.iter().filter(|f| *f != only)), vec![only.to_path_buf()]),
                    None => {
                        let keep = shortest(&mut group.iter());
                        let drop = group.iter().filter(|f| **f != keep).cloned().collect();
                        (keep, drop)
                    }
                };
                for f in drop {
                    let verb = if self.settings.dry_run { "would remove " } else { "removing " };
                    log::info!("{verb}duplicate {} == {}", file_name(&f), file_name(&keep));
                    if !self.settings.dry_run {
                        fs::remove_file(&f).ctx(&f)?;
                        self.md5_index = None; // the index can point at the removed file
                    }
                    merged.push(Duplicate { removed: f, kept: keep.clone() });
                }
            }
        }
        Ok(merged)
    }

    /// MD5 with a (size, mtime) cache. A new run does not hash the same archives again.
    pub fn md5(&mut self, path: &Path) -> Result<String> {
        let cache = match &mut self.md5_cache {
            Some(cache) => cache,
            None => self.md5_cache.insert(load_json_or_default(&self.md5_cache_file)?),
        };
        let meta = fs::metadata(path).ctx(path)?;
        let mtime = meta.mtime() as f64 + meta.mtime_nsec() as f64 * 1e-9;
        let name = file_name(path);
        if let Some(entry) = cache.get(&name)
            && entry.size == meta.len()
            && entry.mtime == mtime
        {
            return Ok(entry.md5.clone());
        }
        let digest = md5sum(path)?;
        cache.insert(name, CachedMd5 { size: meta.len(), mtime, md5: digest.clone() });
        save_json(&self.md5_cache_file, cache)?;
        Ok(digest)
    }

    /// All files in the downloads cache, with the MD5 as key.
    fn archives(&mut self) -> Result<&BTreeMap<String, PathBuf>> {
        if self.md5_index.is_none() {
            let mut index = BTreeMap::new();
            for p in self.download_files() {
                index.insert(self.md5(&p)?, p);
            }
            self.md5_index = Some(index);
        }
        Ok(self.md5_index.get_or_insert_default())
    }

    /// The archive of a mod in the downloads cache. Find it by MD5, or by file name if the collection has no MD5.
    fn find_archive(&mut self, module: &Mod) -> Result<Option<PathBuf>> {
        let md5 = module.source.md5.as_deref().unwrap_or_default().to_lowercase();
        if !md5.is_empty() {
            return Ok(self.archives()?.get(&md5).cloned());
        }
        let name = module.source.logical_filename.to_lowercase();
        if name.is_empty() {
            return Ok(None);
        }
        Ok(self.archives()?.values().find(|p| file_name(p).to_lowercase() == name).cloned())
    }

    pub fn load_cfg(&self) -> Result<OpenMWConfig> {
        let mut cfg = OpenMWConfig::load(&self.settings.openmw_cfg)?;
        if cfg.is_global() {
            log::warn!(
                "{} is the global openmw.cfg of OpenMW. Set OPENMW_CONFIG_DIR to the directory of the user openmw.cfg \
                 (for example ~/.config/openmw). OpenMW reads both files, so data= and content= values in both files \
                 can cause problems.",
                self.settings.openmw_cfg.display()
            );
        }
        let count = cfg.resolve_userdata(&self.settings.data_dir);
        if count > 0 {
            log::info!("openmw.cfg: replaced ?userdata? in {count} paths (some tools cannot read it)");
        }
        Ok(cfg)
    }

    pub fn save_cfg(&self, cfg: &OpenMWConfig) -> Result<()> {
        if self.settings.dry_run {
            log::info!("[dry-run] would write {}:\n{}", self.settings.openmw_cfg.display(), cfg.render()?);
            return Ok(());
        }
        cfg.save(&self.settings.openmw_cfg, Some(&self.settings.state_dir.join("backups")))
    }

    // -- steps -------------------------------------------------------------------------------------

    pub fn fetch(&mut self, reference: &CollectionRef) -> Result<()> {
        let client = self.client()?;
        client.require_premium()?; // fail before downloading anything
        let CollectionArchive { url, revision, collection_name: name } = client.collection_archive(reference)?;
        let suffix = split_ext(&filename_from_url(&url, "x.7z")).1.to_string();
        let archive = self.settings.downloads_dir.join(format!("collection-{}-{revision}{suffix}", reference.slug));
        let previous = if archive.exists() { Some(md5sum(&archive)?) } else { None };
        client.download(&url, &archive, None)?; // always: Nexus edits a draft revision in place, so a cached copy goes stale
        if previous.is_some_and(|p| p != md5sum(&archive).unwrap_or_default()) {
            log::info!("collection {} revision {revision} changed upstream since the last run", reference.slug);
        }
        let target = self.settings.state_dir.join("collections").join(format!("{}-{revision}", reference.slug));
        extract(&archive, &target, self.settings.extract_limit)?;
        let mut manifests: Vec<PathBuf> =
            walk_files(&target).into_iter().filter(|p| file_name(p) == "collection.json").collect();
        manifests.sort_by_key(|p| p.components().count());
        let Some(manifest) = manifests.first() else {
            bail!("{} does not contain collection.json", file_name(&archive));
        };
        let dir = manifest.parent().unwrap_or(&target);
        let rel = dir.strip_prefix(&self.settings.state_dir).unwrap_or(dir);
        let current = Current {
            slug: reference.slug.clone(),
            game: reference.game.clone(),
            revision,
            name: name.clone(),
            dir: rel.to_path_buf(),
            modlist: false,
        };
        save_json(&self.current_file, &current)?;
        let count = mod_count(manifest)?;
        log::info!("collection {name:?} revision {revision}: {count} mods");
        Ok(())
    }

    pub fn download(&mut self) -> Result<()> {
        let current = self.current()?;
        let game = if current.game.is_empty() { "morrowind".to_string() } else { current.game };
        let bundle_dir = self.collection_dir()?.join("bundled");
        let mut missing = Vec::new();
        for module in self.collection()?.mods {
            if self.find_archive(&module)?.is_some() {
                continue;
            }
            if let Err(err) = self.download_mod(&module, &game, &bundle_dir, &mut missing) {
                missing.push(format!("- {}: {err}", module.name));
            }
        }
        if !missing.is_empty() {
            let report = format!(
                "These mods are not hosted on Nexus. Download them by hand into {} (mwpipe matches them by MD5) and run again:\n{}",
                self.settings.downloads_dir.display(),
                missing.join("\n")
            );
            if !self.options.allow_missing {
                return Err(Error::new(report));
            }
            log::warn!("{report}");
        }
        Ok(())
    }

    fn download_mod(&mut self, module: &Mod, game: &str, bundle_dir: &Path, missing: &mut Vec<String>) -> Result<()> {
        let source = &module.source;
        match source.kind {
            SourceKind::Nexus => {
                let client = self.client()?;
                client.require_premium()?;
                let ids =
                    (source.mod_id.as_ref().and_then(|i| i.as_u64()), source.file_id.as_ref().and_then(|i| i.as_u64()));
                let (Some(mod_id), Some(file_id)) = ids else {
                    bail!("the collection has no numeric mod and file ID");
                };
                self.download_url(module, &client.file_url(game, mod_id, file_id)?)
            }
            SourceKind::Bundle => {
                let expression = &source.file_expression;
                if expression.contains(['/', '\\']) {
                    // a pattern with '..' could leave bundled/
                    bail!("the bundled file name of {} has a path separator: {expression:?}", module.name);
                }
                let pattern = glob::Pattern::new(&format!("{expression}*")).ok();
                let bundled = sorted_dir(bundle_dir).into_iter().find(|p| {
                    pattern.as_ref().is_some_and(|pat| pat.matches(&file_name(p)))
                        && p.is_file()
                        && is_inside(bundle_dir, p)
                });
                let Some(bundled) = bundled else {
                    bail!("the bundled file for {} is not in the collection", module.name);
                };
                let dest = self.settings.downloads_dir.join(file_name(&bundled));
                fs::copy(&bundled, &dest).ctx(&bundled)?;
                Ok(())
            }
            SourceKind::Direct if source.url.as_deref().is_some_and(|u| u.starts_with("https://")) => {
                self.download_url(module, source.url.as_deref().unwrap_or_default())
            }
            _ => {
                let url = source.url.as_deref().unwrap_or_default();
                let line = format!("- {}: {url} {}", module.name, source.instructions);
                missing.push(line.trim_end().to_string());
                Ok(())
            }
        }
    }

    fn download_url(&mut self, module: &Mod, url: &str) -> Result<()> {
        let key = module.key();
        let name = filename_from_url(url, &format!("{key}.archive"));
        if self.settings.dry_run {
            log::info!("[dry-run] would download {name}");
            return Ok(());
        }
        let mut dest = self.settings.downloads_dir.join(&name);
        if dest.exists() {
            dest = dest.with_file_name(format!("{key}-{name}")); // same name, different content: keep both
        }
        let md5 = module.source.md5.as_deref();
        self.client()?.download(url, &dest, md5)?;
        self.md5_index = None; // pick up the new file on the next lookup
        Ok(())
    }

    pub fn install(&mut self) -> Result<()> {
        let current = self.current()?;
        let manifest: Manifest = load_json_or_default(&self.manifest_file)?;
        let mut installed: BTreeMap<String, Installed> = BTreeMap::new();
        let mods = self.collection()?.data_order();
        let collection_dir = if current.name.is_empty() { current.slug } else { collection_dir_name(&current.name) };
        for module in &mods {
            let Some(archive) = self.find_archive(module)? else {
                if self.options.allow_missing {
                    log::warn!("not installed (archive is missing): {}", module.name);
                    continue;
                }
                bail!("The archive for {} is missing. Run the download step.", module.name);
            };
            let mod_dir = self.settings.mods_dir.join(&collection_dir).join(module.dir_name());
            let spec = spec_hash(module, &self.md5(&archive)?);
            let key = module.key();
            if let Some(previous) = manifest.mods.get(&key).filter(|p| p.spec == spec)
                && previous.roots.iter().all(|r| r.is_dir())
            {
                if self.options.plugins_only && !self.settings.dry_run {
                    prune_to_plugins(&previous.roots)?; // also slims installs from before this existed
                }
                if self.options.show_options && !previous.options.is_empty() {
                    log::info!("{}", previous.options.join("\n")); // recorded when it was installed
                }
                installed.insert(key, previous.clone());
                continue;
            }
            if module.has_patches {
                log::warn!("{}: mwpipe does not apply the binary patches from the collection", module.name);
            }
            log::info!("installing {}", module.name);
            if self.settings.dry_run {
                continue;
            }
            let mut hints = Vec::new();
            let roots = install_mod(
                module,
                &archive,
                &mod_dir,
                &self.settings.cache_dir.join("scratch"),
                self.options.show_options.then_some(&mut hints),
                self.settings.extract_limit,
            )?;
            if !hints.is_empty() {
                log::info!("{}", hints.join("\n"));
            }
            if self.options.plugins_only {
                prune_to_plugins(&roots)?;
            } else if self.options.lowercase_dds {
                lowercase_textures(&mod_dir)?;
            }
            installed.insert(key, Installed { name: module.name.clone(), spec, roots, options: hints });
            let mut all = manifest.clone();
            all.mods.extend(installed.clone());
            save_json(&self.manifest_file, &all)?;
        }
        // Store the data order for `configure`. Remove the mods that are no longer in the collection.
        if !self.settings.dry_run {
            let order = mods.iter().filter_map(|m| installed.get(&m.key())).flat_map(|e| e.roots.clone()).collect();
            save_json(&self.manifest_file, &Manifest { order: Some(order), mods: installed })?;
        }
        Ok(())
    }

    fn morrowind_files(&self) -> HashSet<String> {
        sorted_dir(&self.settings.morrowind_data).iter().map(|p| file_name(p).to_lowercase()).collect()
    }

    /// Stop if Morrowind.esm is not in the vanilla data folder. Without it, every plugin misses a master.
    pub fn check_morrowind_data(&self) -> Result<()> {
        if !self.morrowind_files().contains("morrowind.esm") {
            bail!(
                "Morrowind.esm is not in {}. Set MORROWIND_DATA_FILES in .env to the folder that contains Morrowind.esm \
                 and Morrowind.bsa. In Docker, mwpipe.sh mounts that folder; if you run 'docker compose' directly, use \
                 the compose.yaml of this version.",
                self.settings.morrowind_data.display()
            );
        }
        Ok(())
    }

    /// Examine the Morrowind installation before the first step, not after hours of downloads.
    ///
    /// configure needs Morrowind.esm, so it is an error for a run with configure. For other steps it is a warning.
    pub fn check_installation(&self, steps: &[Step]) -> Result<()> {
        let files = self.morrowind_files();
        let configure = steps.contains(&Step::Configure);
        if !files.contains("morrowind.esm") {
            if configure {
                self.check_morrowind_data()?;
            }
            log::warn!(
                "Morrowind.esm is not in {}. Set MORROWIND_DATA_FILES in .env.",
                self.settings.morrowind_data.display()
            );
            return Ok(());
        }
        log::info!("Morrowind installation: {}", self.settings.morrowind_data.display());
        let missing: Vec<&str> =
            BASE_MASTERS.iter().chain(BASE_ARCHIVES).filter(|n| !files.contains(&n.to_lowercase())).copied().collect();
        if !missing.is_empty() {
            log::warn!(
                "{} does not have {}. Plugins that need them are skipped.",
                self.settings.morrowind_data.display(),
                missing.join(", ")
            );
        }
        if configure && !self.settings.morrowind_ini.is_file() {
            log::warn!(
                "Morrowind.ini is not at {}. mwpipe uses only the fallback= values in openmw.cfg. \
                 To change the path, set MORROWIND_INI in .env.",
                self.settings.morrowind_ini.display()
            );
        }
        Ok(())
    }

    pub fn configure(&self) -> Result<()> {
        let manifest: Manifest = load_json_or_default(&self.manifest_file)?;
        let mod_roots = manifest.order.unwrap_or_default();
        self.check_morrowind_data()?;
        let mut cfg = self.load_cfg()?;

        cfg.data = std::iter::once(self.settings.morrowind_data.clone())
            .chain(mod_roots.iter().cloned())
            .chain(self.overrides.extra_data.iter().cloned())
            .chain(std::iter::once(self.settings.generated_dir.clone()))
            .collect();
        cfg.archives = BASE_ARCHIVES
            .iter()
            .filter(|a| self.settings.morrowind_data.join(a).exists())
            .map(|a| a.to_string())
            .collect();
        for root in &mod_roots {
            cfg.archives.extend(sorted_dir(root).iter().filter(|p| ext_lower(p) == ".bsa").map(|p| file_name(p)));
        }

        let available = plugins_by_name(&cfg.data[..cfg.data.len() - 1]);
        let collection = if self.current_file.exists() { Some(self.collection()?) } else { None };
        let mut disabled: HashSet<String> = self.overrides.disable.iter().map(|d| d.to_lowercase()).collect();
        if let Some(collection) = &collection {
            disabled.extend(collection.disabled_plugins());
        }
        let mut groundcover: Vec<String> = self.overrides.groundcover.iter().map(|g| g.to_lowercase()).collect();
        let skip: HashSet<String> = groundcover.iter().cloned().chain(disabled.iter().cloned()).collect();
        groundcover.extend(detect_groundcover(&available, &mod_roots, &skip));
        disabled.extend(groundcover.iter().cloned());
        let order = match collection.as_ref().and_then(Collection::plugin_order) {
            Some(order) => order,
            None => {
                // no author load order: masters first, then data order (plox refines it)
                let mut paths: Vec<&PathBuf> = available.values().collect();
                paths.sort_by_key(|p| !matches!(ext_lower(p).as_str(), ".esm" | ".omwgame"));
                paths.iter().map(|p| file_name(p)).collect()
            }
        };
        // Base masters are first. If the order of the collection puts a plugin before a base master
        // (for example, an .esm that must load before Bloodmoon.esm), keep the positions of the collection.
        let base: HashSet<String> = BASE_MASTERS.iter().map(|m| m.to_lowercase()).collect();
        let names: Vec<String> = order.iter().map(|n| n.to_lowercase()).collect();
        let keep_positions =
            names.iter().enumerate().any(|(i, n)| base.contains(n) && names[..i].iter().any(|o| !base.contains(o)));
        let mut content: Vec<String> = BASE_MASTERS
            .iter()
            .filter(|m| {
                available.contains_key(&m.to_lowercase()) && !(keep_positions && names.contains(&m.to_lowercase()))
            })
            .map(|m| m.to_string())
            .collect();
        for name in order.iter().chain(&self.overrides.extra_content) {
            match available.get(&name.to_lowercase()) {
                None => log::warn!("the load order has {name}, but no installed mod provides it"),
                Some(path) if !disabled.contains(&name.to_lowercase()) => content.push(file_name(path)),
                Some(_) => {}
            }
        }
        // The Vortex Morrowind load order usually does not have Lua mods and .omwaddon files.
        let listed: HashSet<String> = content.iter().map(|c| c.to_lowercase()).collect();
        for (key, path) in &available {
            if !listed.contains(key)
                && !disabled.contains(key)
                && matches!(ext_lower(path).as_str(), ".omwscripts" | ".omwaddon")
            {
                content.push(file_name(path));
            }
        }
        cfg.content = drop_missing_masters(&dedupe(&content), &available);
        let groundcover_names: Vec<String> =
            groundcover.iter().filter_map(|g| available.get(g)).map(|p| file_name(p)).collect();
        cfg.groundcover = dedupe(&groundcover_names);

        // The global openmw.cfg of OpenMW has some fallback= values (lighting, inventory, water), but not the
        // values of Morrowind.ini (fonts, weather, ...). Thus add each Morrowind.ini value that is missing, and
        // keep the values that are in openmw.cfg. Without FontColor_* values, the OpenMW Lua UI does not start.
        let existing = cfg.fallbacks();
        if self.settings.morrowind_ini.is_file() {
            let mut added = 0;
            for (name, value) in import_ini_fallbacks(&self.settings.morrowind_ini)? {
                if !existing.contains_key(&name) {
                    cfg.set_fallback(&name, &value);
                    added += 1;
                }
            }
            if added > 0 {
                log::info!("openmw.cfg: added {added} fallback= values from {}", self.settings.morrowind_ini.display());
            }
        } else if !existing.keys().any(|name| name.starts_with("FontColor_")) {
            log::warn!(
                "openmw.cfg has no fallback= values from Morrowind.ini and {} was not found; \
                 OpenMW and its Lua scripts will not work correctly without them",
                self.settings.morrowind_ini.display()
            );
        }
        for (name, value) in &self.overrides.fallback {
            cfg.set_fallback(name, value);
        }
        self.save_cfg(&cfg)?;
        log::info!(
            "openmw.cfg: {} data paths, {} plugins, {} archives",
            cfg.data.len(),
            cfg.content.len(),
            cfg.archives.len()
        );
        Ok(())
    }

    pub fn clean(&self) -> Result<()> {
        let cfg = self.load_cfg()?;
        let available = plugins_by_name(&cfg.data);
        let plugins: Vec<PathBuf> =
            cfg.content.iter().filter_map(|c| available.get(&c.to_lowercase()).cloned()).collect();
        let mut targets: Vec<PathBuf> = plugins
            .iter()
            .filter(|p| ext_lower(p) == ".esp" && p.starts_with(&self.settings.mods_dir))
            .cloned()
            .collect();
        targets.retain(|p| {
            let lua = needs_lua_records(p, &available, &mut HashSet::new());
            if lua {
                log::info!(
                    "not cleaning {}: tes3cmd cannot read OpenMW Lua records (LUAL) in it or its masters",
                    file_name(p)
                );
            }
            !lua
        });
        let changed = tools::tes3cmd_clean(
            self.runner.as_ref(),
            &targets,
            &plugins,
            &self.settings.state_dir.join("tes3cmd"),
            &self.settings.state_dir.join("uncleaned-originals"),
            self.settings.dry_run,
        )?;
        log::info!("tes3cmd cleaned {} of {} plugins", changed.len(), targets.len());
        Ok(())
    }

    /// Remove the generated plugins. Then the tools do not merge their own previous output.
    pub fn strip_generated(&self) -> Result<()> {
        let mut cfg = self.load_cfg()?;
        let generated: HashSet<String> = tools::GENERATED_CONTENT.iter().map(|g| g.to_lowercase()).collect();
        cfg.content.retain(|c| !generated.contains(&c.to_lowercase()));
        cfg.groundcover.retain(|g| g.to_lowercase() != tools::GROUNDCOVER_PLUGIN.to_lowercase());
        if !cfg.data.contains(&self.settings.generated_dir) {
            cfg.data.push(self.settings.generated_dir.clone());
        }
        self.save_cfg(&cfg)
    }

    /// Set the plugin order.
    ///
    /// The author tested the load order of the collection. By default ("auto"), the code keeps it.
    /// plox runs only if the collection has no load order or if you add plugins in the overrides.
    /// "plox" always sorts. "collection" never sorts.
    pub fn sort(&self) -> Result<()> {
        let has_order = self.current_file.exists() && self.collection()?.plugin_order().is_some();
        let rules = &self.overrides.plox_rules;
        let added = !self.overrides.extra_content.is_empty();
        let mode = self.options.sort_mode;
        if mode == SortMode::Collection || (mode == SortMode::Auto && has_order && !added) {
            log::info!("keeping the load order of the collection");
            if !rules.is_empty() {
                log::warn!(
                    "plox_rules ignored: the load order of the collection is kept (use --sort plox to apply them)"
                );
            }
            return Ok(());
        }
        let before = self.load_cfg()?;
        tools::plox_sort(
            self.runner.as_ref(),
            &self.settings.openmw_cfg,
            &self.settings.cache_dir.join("plox"),
            self.settings.dry_run,
            rules,
        )?;
        let after = self.load_cfg()?;
        let sorted_lower = |cfg: &OpenMWConfig| {
            let mut names: Vec<String> = cfg.content.iter().map(|c| c.to_lowercase()).collect();
            names.sort();
            names
        };
        if sorted_lower(&before) != sorted_lower(&after) {
            log::error!("plox changed the set of plugins (not only their order); restoring");
            self.save_cfg(&before)
        } else {
            self.save_cfg(&after) // normalise layout back into the managed block
        }
    }

    pub fn delta(&self) -> Result<()> {
        tools::delta_merge(
            self.runner.as_ref(),
            &self.settings.openmw_cfg,
            &self.settings.generated_dir,
            &self.options.delta_skip,
            self.settings.dry_run,
        )?;
        self.register(&[tools::DELTA_OUTPUT], &[])
    }

    pub fn groundcover(&self) -> Result<()> {
        tools::gocoverify(
            self.runner.as_ref(),
            &self.settings.openmw_cfg,
            &self.settings.generated_dir,
            self.settings.dry_run,
        )?;
        self.register(&[tools::GROUNDCOVER_DELETED], &[tools::GROUNDCOVER_PLUGIN])?;
        let settings_cfg = self.settings.openmw_cfg.parent().unwrap_or(Path::new(".")).join("settings.cfg");
        if !groundcover_enabled(&settings_cfg) {
            log::warn!("enable groundcover: add 'enabled = true' under [Groundcover] in {}", settings_cfg.display());
        }
        Ok(())
    }

    /// The Lumenaire settings: yours, if you made one (read-only in Docker), or the built-in defaults.
    pub fn lumenaire_settings(&self) -> Result<PathBuf> {
        let mine = self.settings.config_dir.join("lumenaire.toml");
        if mine.is_file() {
            return Ok(mine);
        }
        let defaults = self.settings.cache_dir.join("lumenaire-defaults.toml");
        if fs::read_to_string(&defaults).ok().as_deref() != Some(LUMENAIRE_DEFAULTS) {
            fs::create_dir_all(&self.settings.cache_dir).ctx(&self.settings.cache_dir)?;
            fs::write(&defaults, LUMENAIRE_DEFAULTS).ctx(&defaults)?;
        }
        Ok(defaults)
    }

    pub fn lightfix(&self) -> Result<()> {
        let settings = self.lumenaire_settings()?;
        tools::lumenaire(
            self.runner.as_ref(),
            &self.settings.openmw_cfg,
            &self.settings.generated_dir,
            &settings,
            self.options.enlightened_flames,
            self.settings.dry_run,
        )?;
        self.register(&[tools::LIGHTS_OUTPUT], &[])
    }

    /// Report the textures that the winning meshes use and that nothing provides. Show which mod needs each texture.
    pub fn textures(&self) -> Result<()> {
        let cfg = self.load_cfg()?;
        let wanted: HashSet<String> = cfg.archives.iter().map(|a| a.to_lowercase()).collect();
        let archives: Vec<PathBuf> = cfg
            .data
            .iter()
            .filter(|d| d.is_dir())
            .flat_map(|d| sorted_dir(d))
            .filter(|p| p.is_file() && wanted.contains(&file_name(p).to_lowercase()))
            .collect();
        let result = scan_missing_textures(&cfg.data, &archives, &self.settings.mods_dir);
        report_textures(&result, Some(&self.settings.state_dir.join("missing-textures.txt")), 3)
    }

    fn register(&self, content: &[&str], groundcover: &[&str]) -> Result<()> {
        if !self.settings.dry_run {
            for name in content.iter().chain(groundcover) {
                if !self.settings.generated_dir.join(name).is_file() {
                    bail!("{name} is not in {}, but the tool must create it", self.settings.generated_dir.display());
                }
            }
        }
        let mut cfg = self.load_cfg()?;
        cfg.content.extend(content.iter().map(|c| c.to_string()));
        cfg.groundcover.extend(groundcover.iter().map(|g| g.to_string()));
        self.save_cfg(&cfg)
    }

    // -- driver ------------------------------------------------------------------------------------

    pub fn run(&mut self, steps: &[Step], reference: Option<&CollectionRef>) -> Result<()> {
        self.settings.ensure_dirs()?;
        self.check_installation(steps)?;
        let mut stripped = false;
        for step in Step::ALL.into_iter().filter(|s| steps.contains(s)) {
            log::info!("== {step} ==");
            if Step::POSTPROCESS.contains(&step) && !stripped {
                self.strip_generated()?;
                stripped = true;
            }
            match step {
                Step::Fetch => match reference {
                    Some(reference) => self.fetch(reference)?,
                    None => bail!("The fetch step needs a collection URL, an nxm link or a slug."),
                },
                Step::Download => self.download()?,
                Step::Install => self.install()?,
                Step::Configure => self.configure()?,
                Step::Clean => self.clean()?,
                Step::Sort => self.sort()?,
                Step::Delta => self.delta()?,
                Step::Groundcover => self.groundcover()?,
                Step::Lightfix => self.lightfix()?,
                Step::Textures => self.textures()?,
            }
        }
        Ok(())
    }
}

/// Map each lower-case plugin name to its file. Use the OpenMW rule: later data directories have priority.
pub fn plugins_by_name(data_dirs: &[PathBuf]) -> Plugins {
    let mut found = Plugins::new();
    for root in data_dirs.iter().filter(|r| r.is_dir()) {
        for path in sorted_dir(root).into_iter().filter(|p| p.is_file() && is_plugin(p)) {
            let key = file_name(&path).to_lowercase();
            found.shift_remove(&key); // re-insert to keep data order
            found.insert(key, path);
        }
    }
    found
}

/// Read the header record of a TES3-format plugin: its data. None for anything else.
fn tes3_header(path: &Path) -> Option<(fs::File, Vec<u8>)> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != b"TES3" {
        return None;
    }
    let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;
    let mut data = Vec::new();
    (&mut f).take(size).read_to_end(&mut data).ok()?;
    Some((f, data))
}

/// The sub-records of a record body: (tag, data).
fn subrecords(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let tag = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body = &data[(pos + 8).min(data.len())..(pos + 8).saturating_add(size).min(data.len())];
        pos = pos.saturating_add(8).saturating_add(size);
        Some((tag, body))
    })
}

/// A string sub-record: the text up to the first NUL.
fn zstring(data: &[u8]) -> String {
    decode_cp1252(data.split(|&b| b == 0).next().unwrap_or(&[]))
}

/// Master names from the header of a TES3-format plugin. Empty for anything else (scripts, files that cannot be read).
pub fn plugin_masters(path: &Path) -> Vec<String> {
    if !matches!(ext_lower(path).as_str(), ".esp" | ".esm" | ".omwaddon" | ".omwgame") {
        return Vec::new();
    }
    let Some((_, data)) = tes3_header(path) else { return Vec::new() };
    subrecords(&data).filter(|(tag, _)| *tag == b"MAST").map(|(_, body)| zstring(body)).collect()
}

/// Return true if the plugin is an OpenMW groundcover plugin, which belongs on a groundcover= line.
///
/// OpenMW uses a static as groundcover only if its model is in meshes/grass/. A groundcover plugin has
/// only STAT and CELL records, at least one STAT record, and each of its statics uses a model in grass/.
/// The scan stops at the first record of a different type. Thus the scan of a large normal plugin is fast.
/// References to IDs that the plugin does not define are permitted: OpenMW ignores them in groundcover.
pub fn is_groundcover_plugin(path: &Path) -> bool {
    if !matches!(ext_lower(path).as_str(), ".esp" | ".esm" | ".omwaddon") {
        return false;
    }
    let Some((mut f, _)) = tes3_header(path) else { return false };
    let mut statics = 0;
    loop {
        let mut head = [0u8; 16];
        let n = read_up_to(&mut f, &mut head);
        if n == 0 {
            return statics > 0;
        }
        if n < 16 {
            return false;
        }
        let tag = &head[..4];
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;
        match tag {
            b"CELL" => {
                if f.seek(SeekFrom::Current(size as i64)).is_err() {
                    return false;
                }
            }
            b"STAT" => {
                let mut body = Vec::new();
                if (&mut f).take(size).read_to_end(&mut body).is_err() || body.len() as u64 != size {
                    return false;
                }
                let model = subrecords(&body).find(|(t, _)| *t == b"MODL").map(|(_, b)| zstring(b));
                let in_grass = model
                    .is_some_and(|m| m.replace('\\', "/").to_lowercase().trim_start_matches('/').starts_with("grass/"));
                if !in_grass {
                    return false;
                }
                statics += 1;
            }
            _ => return false,
        }
    }
}

fn read_up_to(f: &mut fs::File, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    n
}

/// Return the groundcover plugins of the installed mods (lower-case names), in data order.
fn detect_groundcover(available: &Plugins, mod_roots: &[PathBuf], skip: &HashSet<String>) -> Vec<String> {
    let found: Vec<String> = available
        .iter()
        .filter(|(key, path)| {
            !skip.contains(*key) && mod_roots.iter().any(|root| is_inside(root, path)) && is_groundcover_plugin(path)
        })
        .map(|(key, _)| key.clone())
        .collect();
    if !found.is_empty() {
        let names: Vec<String> = found.iter().map(|k| file_name(&available[k])).collect();
        log::info!("groundcover plugins (groundcover=, not content=): {}", names.join(", "));
    }
    found
}

/// Return true if the plugin or one of its masters has OpenMW LUAL records. tes3cmd rejects these records.
fn needs_lua_records(path: &Path, available: &Plugins, seen: &mut HashSet<PathBuf>) -> bool {
    let Ok(bytes) = fs::read(path) else { return false };
    if bytes.windows(4).any(|w| w == b"LUAL") {
        return true;
    }
    seen.insert(path.to_path_buf());
    plugin_masters(path).iter().any(|m| {
        available
            .get(&m.to_lowercase())
            .is_some_and(|master| !seen.contains(master) && needs_lua_records(master, available, seen))
    })
}

/// Remove the plugins that have masters that are not in the content list. The OpenMW tools stop when they find such plugins.
fn drop_missing_masters(content: &[String], available: &Plugins) -> Vec<String> {
    let mut content = content.to_vec();
    loop {
        let present: HashSet<String> = content.iter().map(|c| c.to_lowercase()).collect();
        let mut broken: IndexMap<String, Vec<String>> = IndexMap::new();
        for name in &content {
            let Some(path) = available.get(&name.to_lowercase()) else { continue };
            let missing: Vec<String> =
                plugin_masters(path).into_iter().filter(|m| !present.contains(&m.to_lowercase())).collect();
            if !missing.is_empty() {
                broken.insert(name.clone(), missing);
            }
        }
        if broken.is_empty() {
            return content;
        }
        for (name, missing) in &broken {
            log::warn!("skipping {name}: missing master {} (not installed or not enabled)", missing.join(", "));
        }
        content.retain(|c| !broken.contains_key(c));
    }
}

/// A hash of what decides the content of an installed mod. The format is the same as in older versions,
/// so that an upgrade does not install every mod again.
fn spec_hash(module: &Mod, archive_md5: &str) -> String {
    let (choices, hashes) = &module.recorded;
    let spec = json!({"md5": archive_md5, "choices": choices, "hashes": hashes, "data": module.overrides.data});
    hex(&Sha256::digest(py_json(&spec).as_bytes()))[..16].to_string()
}

/// Return true if settings.cfg has `enabled = true` in its [Groundcover] section.
fn groundcover_enabled(settings_cfg: &Path) -> bool {
    let Ok(bytes) = fs::read(settings_cfg) else { return false };
    let text = String::from_utf8_lossy(&bytes);
    let mut section = String::new();
    let mut enabled = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
        } else if section == "Groundcover"
            && !line.starts_with(['#', ';'])
            && let Some((key, value)) = line.split_once(['=', ':'])
            && key.trim().eq_ignore_ascii_case("enabled")
        {
            enabled = Some(value.trim().to_lowercase() == "true");
        }
    }
    enabled.unwrap_or(false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::openmw_cfg::quote;
    use crate::testutil::{FakeClient, make_zip, pipeline, settings, strings, tmp, touch, write_json};
    use crate::tools::tests::FnRunner;
    use crate::util::path_str;
    use serde_json::Value;
    use std::cell::RefCell;

    fn tes3(masters: &[&str]) -> Vec<u8> {
        let mut subs = Vec::new();
        for m in masters {
            subs.extend(b"MAST");
            subs.extend(((m.len() + 1) as u32).to_le_bytes());
            subs.extend(m.as_bytes());
            subs.push(0);
            subs.extend(b"DATA");
            subs.extend(8u32.to_le_bytes());
            subs.extend([0u8; 8]);
        }
        let mut out = b"TES3".to_vec();
        for word in [subs.len() as u32, 0, 0] {
            out.extend(word.to_le_bytes());
        }
        out.extend(subs);
        out
    }

    fn record(tag: &[u8], subs: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (t, d) in subs {
            body.extend(*t);
            body.extend((d.len() as u32).to_le_bytes());
            body.extend(*d);
        }
        let mut out = tag.to_vec();
        for word in [body.len() as u32, 0, 0] {
            out.extend(word.to_le_bytes());
        }
        out.extend(body);
        out
    }

    fn stat(id: &str, model: &str) -> Vec<u8> {
        let (id, model) = (format!("{id}\0"), format!("{model}\0"));
        record(b"STAT", &[(b"NAME", id.as_bytes()), (b"MODL", model.as_bytes())])
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn slugified_name() {
        assert_eq!(collection_dir_name("I Heart Vanilla: Director's Cut"), "i-heart-vanilla-director-s-cut");
        assert_eq!(collection_dir_name("!!!"), "collection");
    }

    #[test]
    fn spec_hash_is_the_same_as_in_python() {
        // hashlib.sha256(json.dumps({"md5": "abc", "choices": None, "hashes": None, "data": ["00 Core"]},
        // sort_keys=True).encode()).hexdigest()[:16]
        let mut module = Mod::new(0, "x");
        module.overrides.data = Some(vec!["00 Core".to_string()]);
        let text = py_json(&json!({"md5": "abc", "choices": null, "hashes": null, "data": ["00 Core"]}));
        assert_eq!(text, r#"{"choices": null, "data": ["00 Core"], "hashes": null, "md5": "abc"}"#);
        assert_eq!(spec_hash(&module, "abc"), hex(&Sha256::digest(text.as_bytes()))[..16]);
    }

    #[test]
    fn plugins_by_name_later_directory_wins() {
        let dir = tmp();
        let t = dir.path();
        touch(&t.join("a/Same.esp"), b"x");
        let second = touch(&t.join("b/same.ESP"), b"x");
        touch(&t.join("a/readme.txt"), b"x");
        let found = plugins_by_name(&[t.join("a"), t.join("b"), t.join("missing")]);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), vec![("same.esp".to_string(), second)]);
    }

    #[test]
    fn groundcover_detection() {
        let dir = tmp();
        let cell = record(b"CELL", &[(b"NAME", b"\0"), (b"DATA", &[0u8; 12])]);
        let gmst = record(b"GMST", &[(b"NAME", b"x\0")]);
        let cut = stat("g", "grass\\g.nif");
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            (
                "Grass.esp",
                cat(&[tes3(&[]), stat("rem_g1", "grass\\Rem\\g1.nif"), cell.clone(), stat("rem_g2", "Grass/g2.nif")]),
                true,
            ),
            (
                "Rock.esp",
                cat(&[tes3(&[]), stat("rem_g1", "grass\\g1.nif"), stat("rock", "x\\rock.nif"), cell.clone()]),
                false,
            ),
            ("Quest.esp", cat(&[tes3(&["Morrowind.esm"]), gmst, stat("g", "grass\\g.nif")]), false),
            ("Cells.esp", cat(&[tes3(&[]), cell]), false),
            ("Cut.esp", cat(&[tes3(&[]), cut[..cut.len() - 3].to_vec()]), false),
            ("Lua.omwscripts", b"GLOBAL: x.lua".to_vec(), false),
        ];
        for (name, data, expected) in cases {
            assert_eq!(is_groundcover_plugin(&touch(&dir.path().join(name), &data)), expected, "{name}");
        }
    }

    #[test]
    fn masters_read_and_missing_ones_dropped_transitively() {
        let dir = tmp();
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("Morrowind.esm", tes3(&[])),
            ("A.esp", tes3(&["Morrowind.esm"])),
            ("B.esp", tes3(&["Morrowind.esm", "Absent.esm"])),
            ("C.esp", tes3(&["B.esp"])),
            ("junk.esp", b"x".to_vec()),
        ];
        let mut available = Plugins::new();
        for (name, data) in &files {
            available.insert(name.to_lowercase(), touch(&dir.path().join(name), data));
        }
        assert_eq!(plugin_masters(&available["b.esp"]), ["Morrowind.esm", "Absent.esm"]);
        assert!(plugin_masters(&available["junk.esp"]).is_empty());
        let names: Vec<String> = files.iter().map(|(n, _)| n.to_string()).collect();
        let (kept, _) = crate::util::capture_logs(|| drop_missing_masters(&names, &available));
        assert_eq!(kept, ["Morrowind.esm", "A.esp", "junk.esp"]);
    }

    #[test]
    fn lua_records_found_through_masters() {
        let dir = tmp();
        let lua = touch(&dir.path().join("lua.esp"), &cat(&[tes3(&["Morrowind.esm"]), b"LUAL".to_vec()]));
        let dep = touch(&dir.path().join("dep.esp"), &tes3(&["lua.esp"]));
        let other = touch(&dir.path().join("other.esp"), &tes3(&["Morrowind.esm"]));
        let available: Plugins = [("lua.esp", &lua), ("dep.esp", &dep), ("other.esp", &other)]
            .map(|(k, p)| (k.to_string(), p.clone()))
            .into_iter()
            .collect();
        let results: Vec<bool> =
            [&lua, &dep, &other].map(|p| needs_lua_records(p, &available, &mut HashSet::new())).to_vec();
        assert_eq!(results, [true, true, false]);
    }

    #[test]
    fn groundcover_setting() {
        let dir = tmp();
        let cfg =
            touch(&dir.path().join("settings.cfg"), b"[General]\nenabled = true\n[Groundcover]\nEnabled = TRUE\n");
        assert!(groundcover_enabled(&cfg));
        touch(&cfg, b"[Groundcover]\nenabled = false\n");
        assert!(!groundcover_enabled(&cfg));
        assert!(!groundcover_enabled(&dir.path().join("missing.cfg")));
    }

    fn noop() -> Rc<dyn Runner> {
        Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())))
    }

    #[test]
    fn strip_generated_removes_only_generated_plugins() {
        let dir = tmp();
        let pipe = pipeline(dir.path(), Options::default());
        let cfg = OpenMWConfig {
            content: strings(&["Morrowind.esm", &tools::DELTA_OUTPUT.to_uppercase(), tools::LIGHTS_OUTPUT, "Mod.esp"]),
            groundcover: strings(&[tools::GROUNDCOVER_PLUGIN, "Mine.esp"]),
            ..Default::default()
        };
        pipe.save_cfg(&cfg).unwrap();
        pipe.strip_generated().unwrap();
        let result = pipe.load_cfg().unwrap();
        assert_eq!(result.content, ["Morrowind.esm", "Mod.esp"]);
        assert_eq!(result.groundcover, ["Mine.esp"]);
        assert!(result.data.contains(&pipe.settings.generated_dir));
    }

    #[test]
    fn clean_skips_lua_plugins_and_files_outside_moddata() {
        let dir = tmp();
        let runner = Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())));
        let pipe = pipeline(dir.path(), Options::default()).with_runner(runner.clone());
        let module = pipe.settings.mods_dir.join("coll/mod");
        touch(&module.join("Plain.esp"), &tes3(&[]));
        touch(&module.join("Lua.esp"), &cat(&[tes3(&[]), b"LUAL".to_vec()]));
        touch(&module.join("Big.esm"), &tes3(&[]));
        let outside = touch(&dir.path().join("base/Base.esp"), &tes3(&[]));
        let cfg = OpenMWConfig {
            data: vec![module.clone(), outside.parent().unwrap().to_path_buf()],
            content: strings(&["Plain.esp", "Lua.esp", "Big.esm", "Base.esp", "Unknown.esp"]),
            ..Default::default()
        };
        pipe.save_cfg(&cfg).unwrap();
        let (result, logs) = crate::util::capture_logs(|| pipe.clean());
        result.unwrap();
        let cleaned: Vec<String> = runner.calls.borrow().iter().map(|c| c.last().unwrap().clone()).collect();
        assert_eq!(cleaned, ["Plain.esp"]);
        assert!(logs.iter().any(|(_, l)| l.contains("not cleaning Lua.esp")));
        assert!(logs.iter().any(|(_, l)| l.contains("cleaned 0 of 1")));
    }

    #[test]
    fn register_requires_existing_generated_files() {
        let dir = tmp();
        let pipe = pipeline(dir.path(), Options::default());
        assert!(pipe.register(&["Missing.omwaddon"], &[]).is_err());
        touch(&pipe.settings.generated_dir.join("Made.omwaddon"), b"x");
        pipe.register(&["Made.omwaddon"], &[]).unwrap();
        assert_eq!(pipe.load_cfg().unwrap().content, ["Made.omwaddon"]);
    }

    #[test]
    fn register_in_dry_run_skips_the_file_check() {
        let dir = tmp();
        let mut s = settings(dir.path());
        s.dry_run = true;
        let pipe = Pipeline::new(s, Options::default()).unwrap();
        let (result, logs) = crate::util::capture_logs(|| pipe.register(&["Missing.omwaddon"], &[]));
        result.unwrap();
        assert!(!logs.is_empty());
        assert!(!pipe.settings.openmw_cfg.exists());
    }

    #[test]
    fn configure_stops_without_morrowind_esm() {
        // In Docker, a game folder that is not mounted looks empty. Do not write an openmw.cfg without the masters.
        let dir = tmp();
        let pipe = pipeline(dir.path(), Options::default());
        let err = pipe.configure().unwrap_err();
        assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
        assert!(!pipe.settings.openmw_cfg.exists());
        touch(&pipe.settings.morrowind_data.join("MORROWIND.ESM"), b"x"); // the check ignores the case of the name
        pipe.check_morrowind_data().unwrap();
    }

    #[test]
    fn run_checks_the_installation_first() {
        let dir = tmp();
        let mut pipe = pipeline(dir.path(), Options::default());
        // configure needs Morrowind.esm: stop before the long steps start (download would fail: no collection)
        let err = pipe.run(&[Step::Download, Step::Configure], None).unwrap_err();
        assert!(err.to_string().contains("Morrowind.esm is not in"), "{err}");
        // without configure, it is only a warning
        let (result, logs) = crate::util::capture_logs(|| pipe.run(&[Step::Download], None));
        assert!(result.unwrap_err().to_string().contains("No collection is fetched yet"));
        assert!(logs[0].1.contains("Morrowind.esm is not in"));

        touch(&pipe.settings.morrowind_data.join("Morrowind.esm"), b"x");
        touch(&pipe.settings.morrowind_data.join("Morrowind.bsa"), b"x");
        let (result, logs) = crate::util::capture_logs(|| pipe.check_installation(&[Step::Configure]));
        result.unwrap();
        let text: Vec<&str> = logs.iter().map(|(_, l)| l.as_str()).collect();
        let text = text.join("\n");
        assert!(text.contains("Tribunal.esm, Bloodmoon.esm, Tribunal.bsa, Bloodmoon.bsa"), "{text}");
        assert!(text.contains("Morrowind.ini is not at"));
    }

    #[test]
    fn full_offline() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        for name in ["Morrowind.esm", "Tribunal.esm", "Morrowind.bsa"] {
            touch(&s.morrowind_data.join(name), b"x");
        }
        touch(
            &s.morrowind_data.parent().unwrap().join("Morrowind.ini"),
            b"[General]\nWerewolf FOV=100\n[FontColor]\ncolor_normal=202,165,96\n[LightAttenuation]\nUseConstant=1\n",
        );
        // Like the global openmw.cfg of OpenMW: some fallback= values, but none from Morrowind.ini.
        touch(&s.openmw_cfg, b"encoding=win1252\nfallback=LightAttenuation_UseConstant,0\n");
        touch(&s.openmw_cfg.parent().unwrap().join("settings.cfg"), b"[Groundcover]\nenabled = true\n");
        let archive = make_zip(
            &s.downloads_dir.join("ModA.zip"),
            &[
                ("ModA/Data Files/ModA.esp", "a"),
                ("ModA/Data Files/ModA.bsa", "b"),
                ("ModA/Data Files/scripts.omwscripts", "c"),
            ],
        );
        let coll_dir = s.state_dir.join("collections/test-1");
        write_json(
            &coll_dir.join("collection.json"),
            &json!({
                "info": {"name": "Test"},
                "mods": [{"name": "Mod A", "source": {"type": "nexus", "modId": 1, "fileId": 2, "md5": md5sum(&archive).unwrap()}}],
                "loadOrder": [{"id": "morrowind.esm", "name": "Morrowind.esm", "enabled": true},
                              {"id": "moda.esp", "name": "ModA.esp", "enabled": true},
                              {"id": "scripts.omwscripts", "name": "scripts.omwscripts", "enabled": false}],
            }),
        );
        write_json(
            &s.state_dir.join("current.json"),
            &json!({"slug": "test", "game": "morrowind", "revision": 1, "name": "Test", "dir": path_str(&coll_dir)}),
        );

        let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
        crate::util::capture_logs(|| pipe.run(&[Step::Download, Step::Install, Step::Configure], None)).0.unwrap();
        let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        // the collection lists scripts.omwscripts as disabled, so it is not appended like other Lua plugins
        assert_eq!(cfg.content, ["Morrowind.esm", "Tribunal.esm", "ModA.esp"]);
        assert_eq!(cfg.archives, ["Morrowind.bsa", "ModA.bsa"]);
        assert_eq!(cfg.data[0], s.morrowind_data);
        assert!(cfg.data.iter().any(|d| d.starts_with(s.mods_dir.join("test"))), "mods go under the name slug");
        assert_eq!(cfg.data.last().unwrap(), &s.generated_dir);
        // The missing Morrowind.ini values are added. The values in openmw.cfg stay.
        let expected: BTreeMap<String, String> = [
            ("LightAttenuation_UseConstant", "0"),
            ("General_Werewolf_FOV", "100"),
            ("FontColor_color_normal", "202,165,96"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        assert_eq!(cfg.fallbacks(), expected);

        // Post-processing with fake tools that create the expected outputs.
        let generated = s.generated_dir.clone();
        let runner = Rc::new(FnRunner::new(move |cmd: &[String], cfg_path: &Path, _: &Path| {
            let outputs: &[&str] = match file_name(Path::new(&cmd[0])).as_str() {
                "delta_plugin" => &[tools::DELTA_OUTPUT],
                "gocoverify" => &[tools::GROUNDCOVER_DELETED, tools::GROUNDCOVER_PLUGIN],
                "lumenaire" => &[tools::LIGHTS_OUTPUT],
                "plox" => {
                    // simulate plox: rewrite content lines in a new order
                    let text = fs::read_to_string(cfg_path).unwrap();
                    let (content, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with("content="));
                    let lines: Vec<&str> = rest.into_iter().chain(content.into_iter().rev()).collect();
                    fs::write(cfg_path, lines.join("\n") + "\n").unwrap();
                    &[]
                }
                _ => &[],
            };
            for out in outputs {
                touch(&generated.join(out), b"x");
            }
            Ok(())
        }));
        let post = Step::POSTPROCESS;
        let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner.clone());
        crate::util::capture_logs(|| {
            pipe.run(&post, None).unwrap();
            pipe.run(&post, None).unwrap(); // idempotent re-run
        });
        assert!(!runner.names().contains(&"plox".to_string())); // the collection's load order is trusted by default
        assert_eq!(runner.names().iter().filter(|n| *n == "lumenaire").count(), 2);
        assert!(!s.config_dir.join("lumenaire.toml").exists(), "config is never written");
        let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        let generated_names = [tools::DELTA_OUTPUT, tools::GROUNDCOVER_DELETED, tools::LIGHTS_OUTPUT];
        assert_eq!(cfg.content, [&["Morrowind.esm", "Tribunal.esm", "ModA.esp"][..], &generated_names].concat());
        assert_eq!(cfg.groundcover, [tools::GROUNDCOVER_PLUGIN]);

        // --sort plox: plox runs (here it reverses the order) and generated plugins stay last.
        let opts = Options { sort_mode: SortMode::Plox, ..Options::default() };
        let mut pipe = Pipeline::new(s.clone(), opts).unwrap().with_runner(runner.clone());
        crate::util::capture_logs(|| pipe.run(&post, None)).0.unwrap();
        assert!(runner.names().contains(&"plox".to_string()));
        let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        assert_eq!(cfg.content[0], "ModA.esp");
        assert_eq!(cfg.content[cfg.content.len() - 3..], generated_names);
    }

    fn collection_with_order(s: &Settings, order: &[&str]) {
        let load_order: Vec<Value> =
            order.iter().map(|n| json!({"id": n.to_lowercase(), "name": n, "enabled": true})).collect();
        write_json(
            &s.state_dir.join("collections/c/collection.json"),
            &json!({"info": {"name": "C"}, "mods": [], "loadOrder": load_order}),
        );
        write_json(
            &s.state_dir.join("current.json"),
            &json!({"slug": "c", "game": "morrowind", "revision": 1, "name": "C", "dir": "collections/c"}),
        );
    }

    #[test]
    fn sort_rules_apply_only_with_sort_plox() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        write_json(&s.overrides_file, &json!({"plox_rules": ["[Order]\na.esm\nb.esm"]}));
        collection_with_order(&s, &["a.esm"]);
        let runner = Rc::new(FnRunner::new(|_: &[String], _: &Path, _: &Path| Ok(())));
        let pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner.clone());
        pipe.save_cfg(&pipe.load_cfg().unwrap()).unwrap();
        let (result, logs) = crate::util::capture_logs(|| pipe.sort()); // auto: the collection's order is trusted
        result.unwrap();
        assert!(runner.calls.borrow().is_empty());
        assert!(logs.iter().any(|(_, l)| l.contains("plox_rules ignored")));
        let opts = Options { sort_mode: SortMode::Plox, ..Options::default() };
        crate::util::capture_logs(|| Pipeline::new(s.clone(), opts).unwrap().with_runner(runner.clone()).sort())
            .0
            .unwrap();
        assert_eq!(runner.calls.borrow().len(), 1);
        let rules = fs::read_to_string(s.cache_dir.join("plox/mlox").join(tools::PLOX_USER_RULES)).unwrap();
        assert_eq!(rules, "[Order]\na.esm\nb.esm\n");
    }

    #[test]
    fn groundcover_tool_gets_no_userdata_token() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        touch(&s.openmw_cfg, b"data-local=\"?userdata?data\"\ndata=\"?userdata?data\"\n");
        let seen = Rc::new(RefCell::new(Vec::new()));
        let (seen2, generated) = (seen.clone(), s.generated_dir.clone());
        let runner = Rc::new(FnRunner::new(move |_: &[String], cfg_path: &Path, _: &Path| {
            seen2.borrow_mut().push(fs::read_to_string(cfg_path).unwrap());
            for out in [tools::GROUNDCOVER_DELETED, tools::GROUNDCOVER_PLUGIN] {
                touch(&generated.join(out), b"x");
            }
            Ok(())
        }));
        let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap().with_runner(runner);
        crate::util::capture_logs(|| pipe.run(&[Step::Groundcover], None)).0.unwrap();
        let first = seen.borrow()[0].clone();
        assert!(!first.contains("?userdata?"));
        assert!(first.contains(&format!("data-local={}", quote(&path_str(&s.data_dir.join("data"))))));
    }

    #[test]
    fn collection_order_before_base_master_is_kept() {
        let dir = tmp();
        let s = settings(dir.path());
        for name in ["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm"] {
            touch(&s.morrowind_data.join(name), b"x");
        }
        let module = s.mods_dir.join("c/001 Seafloor");
        touch(&module.join("Distant_Seafloor_2.00.esm"), b"x");
        let order = ["Morrowind.esm", "Tribunal.esm", "Distant_Seafloor_2.00.esm", "Bloodmoon.esm"];
        collection_with_order(&s, &order);
        s.ensure_dirs().unwrap();
        write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [path_str(&module)]}));
        let pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
        crate::util::capture_logs(|| pipe.configure()).0.unwrap();
        assert_eq!(OpenMWConfig::load(&s.openmw_cfg).unwrap().content, order);
    }

    #[test]
    fn groundcover_plugins_are_detected_and_moved_to_groundcover() {
        let dir = tmp();
        let s = settings(dir.path());
        touch(&s.morrowind_data.join("Morrowind.esm"), &tes3(&[]));
        let grass = cat(&[tes3(&[]), stat("g", "grass\\g.nif")]);
        let module = s.mods_dir.join("c/001 Grass");
        touch(&module.join("Rem_AC.esp"), &grass);
        touch(&module.join("Rem_Off.esp"), &grass);
        touch(&module.join("Quest.esp"), &tes3(&["Morrowind.esm"]));
        touch(&s.morrowind_data.join("Manual.esp"), &grass); // not from a mod: unchanged
        write_json(&s.config_dir.join("overrides.json"), &json!({"disable": ["Rem_Off.esp"]}));
        s.ensure_dirs().unwrap();
        write_json(&s.state_dir.join("manifest.json"), &json!({"_order": [path_str(&module)]}));
        crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().configure()).0.unwrap();
        let cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        assert_eq!(cfg.groundcover, ["Rem_AC.esp"]);
        assert!(!cfg.content.contains(&"Rem_AC.esp".to_string()));
        assert!(!cfg.content.contains(&"Rem_Off.esp".to_string()));
        assert!(cfg.content.contains(&"Manual.esp".to_string()));
    }

    #[test]
    fn textures_step_reports_and_writes_list() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        let module = s.mods_dir.join("coll/000 Facelift");
        touch(&module.join("meshes/b/hair.nif"), &crate::textures::tests::nif(&["bh\\bh_fp_hair.tga"]));
        let mut cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        cfg.data = vec![s.morrowind_data.clone(), module, s.generated_dir.clone()];
        cfg.save(&s.openmw_cfg, Some(&s.state_dir.join("backups"))).unwrap();
        let (result, logs) =
            crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().textures());
        result.unwrap();
        assert!(logs.iter().any(|(_, l)| l.contains("000 Facelift: 1 missing")));
        let listing = fs::read_to_string(s.state_dir.join("missing-textures.txt")).unwrap();
        assert!(listing.contains("bh/bh_fp_hair\t000 Facelift\tb/hair.nif"));
    }

    #[test]
    fn edited_revision_is_picked_up() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        let client = Rc::new(FakeClient::default());
        let mods = Rc::new(RefCell::new(vec!["A"]));
        let mods2 = mods.clone();
        *client.download_fn.borrow_mut() = Some(Box::new(move |_url: &str, dest: &Path| {
            // Nexus rewrites revision 1 in place
            let names: Vec<Value> = mods2.borrow().iter().map(|n| json!({"name": n})).collect();
            let text = json!({"info": {"name": "C"}, "mods": names}).to_string();
            make_zip(dest, &[("collection.json", text.as_str())]);
        }));
        let reference = CollectionRef { game: "morrowind".into(), slug: "abc123".into(), revision: Some(1) };
        let factory_client = client.clone();
        let mut pipe = Pipeline::new(s.clone(), Options::default())
            .unwrap()
            .with_client(Box::new(move || Ok(factory_client.clone() as Rc<dyn Nexus>)));
        crate::util::capture_logs(|| pipe.fetch(&reference)).0.unwrap();
        assert_eq!(pipe.collection().unwrap().mods.len(), 1);
        mods.borrow_mut().push("Facelift");
        let (result, logs) = crate::util::capture_logs(|| pipe.fetch(&reference));
        result.unwrap();
        let names: Vec<String> = pipe.collection().unwrap().mods.into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["A", "Facelift"]);
        assert!(logs.iter().any(|(_, l)| l.contains("changed upstream")));
    }

    #[test]
    fn bundled_file_expression_cannot_leave_the_bundle() {
        let dir = tmp();
        let s = settings(dir.path());
        s.ensure_dirs().unwrap();
        touch(&s.state_dir.join("secret.txt"), b"secret");
        let coll = s.state_dir.join("collections/c-1");
        fs::create_dir_all(coll.join("bundled")).unwrap();
        write_json(
            &coll.join("collection.json"),
            &json!({"mods": [{"name": "Evil", "source": {"type": "bundle", "fileExpression": "../../../secret"}}]}),
        );
        write_json(
            &s.state_dir.join("current.json"),
            &json!({"slug": "c", "game": "morrowind", "revision": 1, "name": "C", "dir": "collections/c-1"}),
        );
        let err = Pipeline::new(s.clone(), Options::default()).unwrap().download().unwrap_err();
        assert!(err.to_string().contains("path separator"), "{err}");
        assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 0);
    }

    #[test]
    fn lumenaire_settings_prefer_the_user_file() {
        let dir = tmp();
        let pipe = pipeline(dir.path(), Options::default());
        let defaults = pipe.lumenaire_settings().unwrap();
        assert_eq!(fs::read_to_string(&defaults).unwrap(), LUMENAIRE_DEFAULTS);
        assert!(!defaults.starts_with(&pipe.settings.config_dir), "config is never written");
        let mine = touch(&pipe.settings.config_dir.join("lumenaire.toml"), b"# mine");
        assert_eq!(pipe.lumenaire_settings().unwrap(), mine);
        let runner = noop();
        let pipe = pipe.with_runner(runner);
        touch(&pipe.settings.generated_dir.join(tools::LIGHTS_OUTPUT), b"x");
        crate::util::capture_logs(|| pipe.lightfix()).0.unwrap();
    }

    #[test]
    fn shipped_config_matches_bundled_defaults() {
        // ./config/lumenaire.toml (mounted by compose.yaml) is a copy of the built-in defaults.
        // ./config/overrides.json is user-edited, so only its shape is checked.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("config");
        assert_eq!(fs::read_to_string(root.join("lumenaire.toml")).unwrap(), LUMENAIRE_DEFAULTS);
        assert!(
            serde_json::from_str::<Value>(&fs::read_to_string(root.join("overrides.json")).unwrap())
                .unwrap()
                .is_object()
        );
    }

    #[test]
    fn dedupe_downloads() {
        let dir = tmp();
        let mut pipe = pipeline(dir.path(), Options::default());
        let d = &pipe.settings.downloads_dir.clone();
        touch(&d.join("Mod-1-0.7z"), b"same");
        touch(&d.join("5-50-Mod-1-0.7z"), b"same");
        touch(&d.join("other.7z"), b"different");
        let merged = crate::util::capture_logs(|| pipe.dedupe_downloads(None)).0.unwrap();
        let names: Vec<(String, String)> = merged.iter().map(|d| (file_name(&d.removed), file_name(&d.kept))).collect();
        assert_eq!(names, [("5-50-Mod-1-0.7z".to_string(), "Mod-1-0.7z".to_string())]);
        assert_eq!(crate::testutil::names_in(d), ["Mod-1-0.7z", "other.7z"]);
    }

    #[test]
    fn dedupe_dry_run_keeps_everything() {
        let dir = tmp();
        let mut s = settings(dir.path());
        s.dry_run = true;
        s.ensure_dirs().unwrap();
        touch(&s.downloads_dir.join("a.7z"), b"same");
        touch(&s.downloads_dir.join("bb.7z"), b"same");
        crate::util::capture_logs(|| Pipeline::new(s.clone(), Options::default()).unwrap().dedupe_downloads(None))
            .0
            .unwrap();
        assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 2);
    }

    #[test]
    fn fresh_download_identical_to_existing_is_merged() {
        let dir = tmp();
        let mut pipe = pipeline(dir.path(), Options::default());
        let d = pipe.settings.downloads_dir.clone();
        touch(&d.join("Mod-1.7z"), b"same");
        touch(&d.join("Mod-1-copy.7z"), b"same");
        let kept = crate::util::capture_logs(|| pipe.dedupe_downloads(Some(&d.join("Mod-1-copy.7z")))).0.unwrap();
        assert_eq!(kept.iter().map(|d| file_name(&d.kept)).collect::<Vec<_>>(), ["Mod-1.7z"]);
        assert!(!d.join("Mod-1-copy.7z").exists());
    }

    #[test]
    fn md5_cache_keeps_its_format() {
        let dir = tmp();
        let mut pipe = pipeline(dir.path(), Options::default());
        let archive = touch(&pipe.settings.downloads_dir.join("a.7z"), b"abc");
        let md5 = pipe.md5(&archive).unwrap();
        let cache: Value = serde_json::from_str(&fs::read_to_string(&pipe.md5_cache_file).unwrap()).unwrap();
        let entry = cache["a.7z"].as_array().unwrap();
        assert_eq!((entry.len(), &entry[0], &entry[2]), (3, &serde_json::json!(3), &serde_json::json!(md5)));
        assert!(entry[1].is_f64());
    }

    #[test]
    fn dedupe_downloads_updates_the_md5_index() {
        let dir = tmp();
        let mut pipe = pipeline(dir.path(), Options::default());
        let d = pipe.settings.downloads_dir.clone();
        touch(&d.join("a.7z"), b"same");
        touch(&d.join("b-copy.7z"), b"same"); // the index keeps the last file of a hash: this one
        let md5 = pipe.md5(&d.join("a.7z")).unwrap();
        assert_eq!(pipe.archives().unwrap()[&md5], d.join("b-copy.7z"));
        crate::util::capture_logs(|| pipe.dedupe_downloads(None)).0.unwrap();
        assert_eq!(pipe.archives().unwrap()[&md5], d.join("a.7z"));
    }
}
