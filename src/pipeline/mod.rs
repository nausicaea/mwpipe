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

mod plugins;
mod steps;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use clap::ValueEnum;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::bail;
use crate::collection::{Collection, Mod, Overrides};
use crate::nexus::{CollectionRef, Nexus};
use crate::openmw_cfg::OpenMWConfig;
use crate::settings::Settings;
use crate::tools::{Runner, SystemRunner};
use crate::util::{
    Context, Result, ext_lower, file_name, load_json, load_json_or_default, md5sum, save_json, sorted_dir,
};

pub use plugins::plugins_by_name;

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
pub const LUMENAIRE_DEFAULTS: &str = include_str!("../../data/lumenaire.toml");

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
