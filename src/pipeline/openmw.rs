//! The steps that change openmw.cfg and start the tools: configure, clean, sort, delta, groundcover, lightfix
//! and textures. They use only a `Workspace`: no Nexus client and no downloads cache.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::bail;
use crate::collection::Collection;
use crate::mlox;
use crate::openmw_cfg::{OpenMWConfig, dedupe, import_ini_fallbacks};
use crate::textures::{report as report_textures, scan_missing_textures};
use crate::tools::{self};
use crate::util::{Context, Reports, Result, ext_lower, file_name, load_json_or_default, sorted_dir};
use crate::voices::output::{output_dirs, rename_old_dirs};

use super::plugins::{archive_files, detect_groundcover, drop_missing_masters, needs_lua_records, plugins_by_name};
use super::{BASE_ARCHIVES, BASE_MASTERS, LUMENAIRE_DEFAULTS, Manifest, Plugins, SortMode, Step, Workspace};

/// Remove the damaged BSAs from the fallback-archive= lines, with a warning for each. If more than one data folder has a
/// BSA with the same name, each of them must be correct: the tools do not all use the same one.
fn drop_damaged_archives(cfg: &mut OpenMWConfig) {
    let mut damaged = HashSet::new();
    for path in archive_files(&cfg.archives, &cfg.data) {
        if let Err(err) = crate::bsa::check(&path) {
            log::warn!("the archive {} is damaged, thus mwpipe does not use it in openmw.cfg: {err}", path.display());
            damaged.insert(file_name(&path).to_lowercase());
        }
    }
    cfg.archives.retain(|name| !damaged.contains(&name.to_lowercase()));
}

impl Workspace {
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
        if !self.settings.dry_run {
            rename_old_dirs(&self.settings.voices_dir())?;
        }
        let (data, generated) = self.data_paths(&mod_roots);
        cfg.data = data;
        cfg.archives = self.archive_names(&mod_roots);
        drop_damaged_archives(&mut cfg);
        let collection = if self.current_file.exists() { Some(self.collection()?) } else { None };
        let plugins = self.plugin_sets(&cfg.data[..cfg.data.len() - generated], &mod_roots, collection.as_ref());
        let order = match collection.as_ref().and_then(Collection::plugin_order) {
            Some(order) => order,
            None => plugins.data_order(),
        };
        cfg.content = plugins.content(&order, &self.overrides.extra_content);
        cfg.groundcover = plugins.groundcover_files();
        self.add_ini_fallbacks(&mut cfg)?;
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

    /// The data= lines: the base game, the mods, the extra data of the overrides and the generated folders. The
    /// output of the voices step (one directory for each source) has the highest priority (see `Workspace::voices`).
    /// Also return the number of generated folders at the end.
    fn data_paths(&self, mod_roots: &[PathBuf]) -> (Vec<PathBuf>, usize) {
        let mut data: Vec<PathBuf> = std::iter::once(self.settings.morrowind_data.clone())
            .chain(mod_roots.iter().cloned())
            .chain(self.overrides.extra_data.iter().cloned())
            .chain(std::iter::once(self.settings.generated_dir.clone()))
            .collect();
        let voices = output_dirs(&self.settings.voices_dir());
        let generated = 1 + voices.len();
        data.extend(voices);
        (data, generated)
    }

    /// The fallback-archive= lines: the BSAs of the base game, then the BSAs of the mods.
    fn archive_names(&self, mod_roots: &[PathBuf]) -> Vec<String> {
        let mut archives: Vec<String> = BASE_ARCHIVES
            .iter()
            .filter(|a| self.settings.morrowind_data.join(a).exists())
            .map(std::string::ToString::to_string)
            .collect();
        for root in mod_roots {
            archives.extend(sorted_dir(root).iter().filter(|p| ext_lower(p) == "bsa").map(|p| file_name(p)));
        }
        archives
    }

    /// The plugins in the data folders (without the generated folders), with the plugins that the overrides and
    /// the collection disable, and the groundcover plugins.
    fn plugin_sets(&self, data: &[PathBuf], mod_roots: &[PathBuf], collection: Option<&Collection>) -> PluginSets {
        let available = plugins_by_name(data);
        let mut disabled: HashSet<String> = self.overrides.disable.iter().map(|d| d.to_lowercase()).collect();
        if let Some(collection) = collection {
            disabled.extend(collection.disabled_plugins());
        }
        let mut groundcover: Vec<String> = self.overrides.groundcover.iter().map(|g| g.to_lowercase()).collect();
        let skip: HashSet<String> = groundcover.iter().cloned().chain(disabled.iter().cloned()).collect();
        groundcover.extend(detect_groundcover(&available, mod_roots, &skip));
        disabled.extend(groundcover.iter().cloned());
        PluginSets { available, disabled, groundcover }
    }

    /// Add each value of Morrowind.ini that openmw.cfg does not have.
    ///
    /// The global openmw.cfg of OpenMW has some fallback= values (lighting, inventory, water), but not the values
    /// of Morrowind.ini (fonts, weather, ...). Thus add each Morrowind.ini value that is missing, and keep the
    /// values that are in openmw.cfg. Without FontColor_* values, the OpenMW Lua UI does not start.
    fn add_ini_fallbacks(&self, cfg: &mut OpenMWConfig) -> Result<()> {
        let existing = cfg.fallbacks();
        let ini = &self.settings.morrowind_ini;
        if !ini.is_file() {
            if !existing.keys().any(|name| name.starts_with("FontColor_")) {
                log::warn!(
                    "openmw.cfg has no fallback= values from Morrowind.ini and {} was not found; \
                     OpenMW and its Lua scripts will not work correctly without them",
                    ini.display()
                );
            }
            return Ok(());
        }
        let mut added = 0;
        for (name, value) in import_ini_fallbacks(ini)? {
            if !existing.contains_key(&name) {
                cfg.set_fallback(&name, &value);
                added += 1;
            }
        }
        if added > 0 {
            log::info!("openmw.cfg: added {added} fallback= values from {}", ini.display());
        }
        Ok(())
    }

    pub fn clean(&self) -> Result<()> {
        let cfg = self.load_cfg()?;
        let available = plugins_by_name(&cfg.data);
        let plugins: Vec<PathBuf> =
            cfg.content.iter().filter_map(|c| available.get(&c.to_lowercase()).cloned()).collect();
        let mut targets: Vec<PathBuf> = plugins
            .iter()
            .filter(|p| ext_lower(p) == "esp" && p.starts_with(&self.settings.mods_dir))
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

    /// Remove the generated plugins and the damaged archives. Then the tools do not merge their own previous output, and
    /// do not read a damaged archive.
    pub fn strip_generated(&self) -> Result<()> {
        let mut cfg = self.load_cfg()?;
        let generated: HashSet<String> = tools::GENERATED_CONTENT.iter().map(|g| g.to_lowercase()).collect();
        cfg.content.retain(|c| !generated.contains(&c.to_lowercase()));
        cfg.groundcover.retain(|g| g.to_lowercase() != tools::GROUNDCOVER_PLUGIN.to_lowercase());
        if !cfg.data.contains(&self.settings.generated_dir) {
            cfg.data.push(self.settings.generated_dir.clone());
        }
        drop_damaged_archives(&mut cfg); // an earlier version of mwpipe can have added them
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
        let source = mlox::source()?;
        tools::plox_sort(
            self.runner.as_ref(),
            &self.settings.openmw_cfg,
            &self.settings.cache_dir.join("plox"),
            self.settings.dry_run,
            rules,
            source.as_ref(),
        )?;
        let after = self.load_cfg()?;
        let sorted_lower = |cfg: &OpenMWConfig| {
            let mut names: Vec<String> = cfg.content.iter().map(|c| c.to_lowercase()).collect();
            names.sort();
            names
        };
        if sorted_lower(&before) == sorted_lower(&after) {
            self.save_cfg(&after) // normalise layout back into the managed block
        } else {
            log::error!("plox changed the set of plugins (not only their order); restoring");
            self.save_cfg(&before)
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
    pub fn textures(&self, reports: &mut Reports) -> Result<()> {
        let cfg = self.load_cfg()?;
        let archives = archive_files(&cfg.archives, &cfg.data);
        let result = scan_missing_textures(&cfg.data, &archives, &self.settings.mods_dir);
        report_textures(reports, &result, Some(&self.settings.state_dir.join("missing-textures.txt")), 3)
    }

    pub(super) fn register(&self, content: &[&str], groundcover: &[&str]) -> Result<()> {
        if !self.settings.dry_run {
            for name in content.iter().chain(groundcover) {
                if !self.settings.generated_dir.join(name).is_file() {
                    bail!("{name} is not in {}, but the tool must create it", self.settings.generated_dir.display());
                }
            }
        }
        let mut cfg = self.load_cfg()?;
        cfg.content.extend(content.iter().map(std::string::ToString::to_string));
        cfg.groundcover.extend(groundcover.iter().map(std::string::ToString::to_string));
        self.save_cfg(&cfg)
    }
}

/// Return true if settings.cfg has `enabled = true` in its `[Groundcover]` section.
pub(super) fn groundcover_enabled(settings_cfg: &Path) -> bool {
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

/// The plugins for the content= and groundcover= lines of openmw.cfg.
struct PluginSets {
    /// Lower-case file name -> path, in data order.
    available: Plugins,
    /// Lower-case file names: disabled by the overrides or the collection, and the groundcover plugins.
    disabled: HashSet<String>,
    /// Lower-case file names of the groundcover plugins.
    groundcover: Vec<String>,
}

impl PluginSets {
    /// The load order without the order of a collection: the masters first, then the data order (plox refines
    /// it).
    fn data_order(&self) -> Vec<String> {
        let mut paths: Vec<&PathBuf> = self.available.values().collect();
        paths.sort_by_key(|p| !matches!(ext_lower(p).as_str(), "esm" | "omwgame"));
        paths.iter().map(|p| file_name(p)).collect()
    }

    /// The content= lines: the base masters, the plugins of `order` and `extra`, then the Lua mods and the
    /// .omwaddon files that `order` does not have. Without disabled plugins and plugins with missing masters.
    ///
    /// The base masters are first. If `order` puts a plugin before a base master (for example, an .esm that must
    /// load before Bloodmoon.esm), keep the positions of `order`.
    fn content(&self, order: &[String], extra: &[String]) -> Vec<String> {
        let base: HashSet<String> = BASE_MASTERS.iter().map(|m| m.to_lowercase()).collect();
        let names: Vec<String> = order.iter().map(|n| n.to_lowercase()).collect();
        let keep_positions =
            names.iter().enumerate().any(|(i, n)| base.contains(n) && names[..i].iter().any(|o| !base.contains(o)));
        let mut content: Vec<String> = BASE_MASTERS
            .iter()
            .filter(|m| {
                self.available.contains_key(&m.to_lowercase()) && !(keep_positions && names.contains(&m.to_lowercase()))
            })
            .map(std::string::ToString::to_string)
            .collect();
        for name in order.iter().chain(extra) {
            match self.available.get(&name.to_lowercase()) {
                None => log::warn!("the load order has {name}, but no installed mod provides it"),
                Some(path) if !self.disabled.contains(&name.to_lowercase()) => content.push(file_name(path)),
                Some(_) => {}
            }
        }
        // The Vortex Morrowind load order usually does not have Lua mods and .omwaddon files.
        let listed: HashSet<String> = content.iter().map(|c| c.to_lowercase()).collect();
        for (key, path) in &self.available {
            if !listed.contains(key)
                && !self.disabled.contains(key)
                && matches!(ext_lower(path).as_str(), "omwscripts" | "omwaddon")
            {
                content.push(file_name(path));
            }
        }
        drop_missing_masters(&dedupe(&content), &self.available)
    }

    /// The groundcover= lines: the file names of the groundcover plugins that are installed.
    fn groundcover_files(&self) -> Vec<String> {
        let names: Vec<String> =
            self.groundcover.iter().filter_map(|g| self.available.get(g)).map(|p| file_name(p)).collect();
        dedupe(&names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// Plugins in data order, without files (thus without masters). `disabled` and `groundcover` are lower-case.
    fn sets(names: &[&str], disabled: &[&str], groundcover: &[&str]) -> PluginSets {
        PluginSets {
            available: names.iter().map(|n| (n.to_lowercase(), PathBuf::from(format!("/data/{n}")))).collect(),
            disabled: disabled.iter().map(|d| d.to_string()).collect(),
            groundcover: groundcover.iter().map(|g| g.to_string()).collect(),
        }
    }

    const BASE: [&str; 3] = ["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm"];

    #[rstest]
    #[case::masters_first(&["b.esp", "Morrowind.esm", "a.esm"], &["Morrowind.esm", "a.esm", "b.esp"])]
    #[case::data_order(&["b.esp", "a.esp"], &["b.esp", "a.esp"])]
    fn the_data_order_puts_the_masters_first(#[case] names: &[&str], #[case] expected: &[&str]) {
        assert_eq!(sets(names, &[], &[]).data_order(), expected);
    }

    #[rstest]
    #[case::base_masters_first(&["Tribunal.esm", "a.esp"], &[], &["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm", "a.esp"])]
    #[case::keep_the_positions(
        &["Morrowind.esm", "Tribunal.esm", "a.esm", "Bloodmoon.esm"],
        &[],
        &["Morrowind.esm", "Tribunal.esm", "a.esm", "Bloodmoon.esm"]
    )]
    #[case::extra_content(&["a.esp"], &["x.esp"], &["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm", "a.esp", "x.esp"])]
    fn the_content_follows_the_order(#[case] order: &[&str], #[case] extra: &[&str], #[case] expected: &[&str]) {
        let names: Vec<&str> = BASE.iter().copied().chain(["a.esp", "a.esm", "x.esp"]).collect();
        let order: Vec<String> = order.iter().map(|o| o.to_string()).collect();
        let extra: Vec<String> = extra.iter().map(|e| e.to_string()).collect();
        assert_eq!(sets(&names, &[], &[]).content(&order, &extra), expected);
    }

    #[test]
    fn disabled_plugins_are_not_in_the_content_and_lua_mods_are_added() {
        let names = ["Morrowind.esm", "a.esp", "grass.esp", "lua.omwscripts", "off.omwaddon"];
        let plugins = sets(&names, &["grass.esp", "off.omwaddon"], &["grass.esp"]);
        let order = vec!["Morrowind.esm".to_string(), "a.esp".to_string(), "grass.esp".to_string(), "gone.esp".into()];
        assert_eq!(plugins.content(&order, &[]), ["Morrowind.esm", "a.esp", "lua.omwscripts"]);
        assert_eq!(plugins.groundcover_files(), ["grass.esp"]);
    }
}
