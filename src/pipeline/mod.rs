//! The pipeline steps. Each step is idempotent. Each step stores its results in Settings.state_dir
//! (downloads and hashes in Settings.cache_dir, editable files in Settings.config_dir).
//!
//! ```text
//!   fetch       collection URL/nxm/slug -> collection.json
//!   download    every mod archive through the Premium API (the step uses the files that are in the downloads cache already)
//!   install     extract archives into ModData/<collection-name-slug>/, one data folder per mod
//!   configure   rewrite data=, fallback-archive=, content=, groundcover= (+ fallback= if missing)
//!   clean       (optional) tes3cmd clean on the collection plugins
//!   sort        keep the load order of the collection, or sort with plox (see Workspace::sort)
//!   delta       delta_plugin merge  -> Generated/delta-merged.omwaddon
//!   groundcover GOCoverify          -> Generated/deleted_groundcover.omwaddon, groundcover.omwaddon, meshes/
//!   lightfix    Lumenaire           -> Generated/Lumenaire.omwaddon
//!   voices      (the command `voices`) Voices of Vvardenfell files from a TTS service -> GeneratedVoices/
//!   textures    report textures that meshes use and no data folder or BSA provides (read-only, optional: --check-textures)
//! ```

mod openmw;
mod plugins;
mod steps;
#[cfg(test)]
mod tests;
mod voices;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use clap::ValueEnum;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::bail;
use crate::collection::{Collection, Mod, Overrides};
use crate::downloads::DownloadCache;
use crate::nexus::{CollectionRef, Nexus};
use crate::openmw_cfg::OpenMWConfig;
use crate::settings::Settings;
use crate::tools::{Runner, SystemRunner};
use crate::util::{Reports, Result, load_json, load_json_or_default, save_json};
use crate::voices::filter::Filter;

pub use plugins::plugins_by_name;
pub use voices::ForgetOptions;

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
    Voices,
    Textures,
}

impl Step {
    pub const ALL: [Step; 11] = [
        Step::Fetch,
        Step::Download,
        Step::Install,
        Step::Configure,
        Step::Clean,
        Step::Sort,
        Step::Delta,
        Step::Groundcover,
        Step::Lightfix,
        Step::Voices,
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
            Step::Voices => "voices",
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

/// How the `sort` step sets the plugin order (see `Workspace::sort`).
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

/// The steps of `run` without options: every step but clean, voices and textures.
pub fn default_steps() -> Vec<Step> {
    Step::ALL.into_iter().filter(|s| !matches!(s, Step::Clean | Step::Voices | Step::Textures)).collect()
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
    pub voices_filter: Filter, // the files that the voices step makes
    /// The most texts that the voices step makes (0: no limit). None: `limit` in `[lines]` of voices.toml.
    pub voices_limit: Option<usize>,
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
            voices_filter: Filter::default(),
            voices_limit: None,
        }
    }
}

pub type ClientFactory = Box<dyn Fn() -> Result<Rc<dyn Nexus>>>;

/// Lower-case plugin name -> file, in data order (OpenMW rule: later data directories have priority).
pub type Plugins = IndexMap<String, PathBuf>;

/// Make `current` the current collection (state/current.json), and run `steps` on it.
///
/// `publish` uses this to install a collection that it made. The result is the workspace, to read the results.
pub fn run_collection(
    settings: Settings,
    options: Options,
    client: Rc<dyn Nexus>,
    runner: Rc<dyn Runner>,
    reports: &mut Reports,
    current: &Current,
    steps: &[Step],
) -> Result<Workspace> {
    let mut pipe =
        Pipeline::new(settings, options)?.with_client(Box::new(move || Ok(client.clone()))).with_runner(runner);
    save_json(&pipe.ws.current_file, current)?;
    pipe.run(steps, None, reports)?;
    Ok(pipe.ws)
}

/// The parts of a pipeline that the openmw.cfg steps use (see `openmw.rs`). It has no Nexus client and no
/// downloads cache.
pub struct Workspace {
    pub settings: Settings,
    pub options: Options,
    pub overrides: Overrides,
    runner: Rc<dyn Runner>,
    pub current_file: PathBuf,
    pub manifest_file: PathBuf,
}

/// Runs the pipeline steps. `run` calls the steps in the order of `Step::ALL`.
pub struct Pipeline {
    pub ws: Workspace,
    pub downloads: DownloadCache,
    client_factory: Option<ClientFactory>,
    client: Option<Rc<dyn Nexus>>, // made by client_factory on first use
}

impl Pipeline {
    pub fn new(settings: Settings, options: Options) -> Result<Self> {
        Ok(Pipeline {
            downloads: DownloadCache::new(&settings),
            ws: Workspace::new(settings, options)?,
            client_factory: None,
            client: None,
        })
    }

    pub fn with_client(mut self, factory: ClientFactory) -> Self {
        self.client_factory = Some(factory);
        self
    }

    pub fn with_runner(mut self, runner: Rc<dyn Runner>) -> Self {
        self.ws.runner = runner;
        self
    }

    fn client(&mut self) -> Result<Rc<dyn Nexus>> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let Some(factory) = &self.client_factory else {
            bail!("This step needs the Nexus API, but no key is configured.");
        };
        Ok(self.client.insert(factory()?).clone())
    }

    /// The archive of a mod in the downloads cache. Find it by MD5, or by file name if the collection has no MD5.
    fn find_archive(&mut self, module: &Mod) -> Result<Option<PathBuf>> {
        let md5 = module.source.md5.as_deref().unwrap_or_default();
        self.downloads.find(md5, &module.source.logical_filename)
    }

    // -- driver ------------------------------------------------------------------------------------

    /// Run `steps`. The steps write their reports to `reports` (tables on stdout, or `--json`).
    pub fn run(&mut self, steps: &[Step], reference: Option<&CollectionRef>, reports: &mut Reports) -> Result<()> {
        self.ws.settings.ensure_dirs()?;
        self.ws.check_installation(steps)?;
        let mut stripped = false;
        for step in Step::ALL.into_iter().filter(|s| steps.contains(s)) {
            log::info!("== {step} ==");
            if Step::POSTPROCESS.contains(&step) && !stripped {
                self.ws.strip_generated()?;
                stripped = true;
            }
            match step {
                Step::Fetch => match reference {
                    Some(reference) => self.fetch(reference)?,
                    None => bail!("The fetch step needs a collection URL, an nxm link or a slug."),
                },
                Step::Download => self.download()?,
                Step::Install => self.install()?,
                Step::Configure => self.ws.configure()?,
                Step::Clean => self.ws.clean()?,
                Step::Sort => self.ws.sort()?,
                Step::Delta => self.ws.delta()?,
                Step::Groundcover => self.ws.groundcover()?,
                Step::Lightfix => self.ws.lightfix()?,
                Step::Voices => self.ws.voices(reports)?,
                Step::Textures => self.ws.textures(reports)?,
            }
        }
        Ok(())
    }
}

impl Workspace {
    pub fn new(settings: Settings, options: Options) -> Result<Self> {
        Ok(Workspace {
            overrides: load_json_or_default(&settings.overrides_file)?,
            current_file: settings.state_dir.join("current.json"),
            manifest_file: settings.state_dir.join("manifest.json"),
            settings,
            options,
            runner: Rc::new(SystemRunner),
        })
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
}
