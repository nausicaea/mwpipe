//! The steps of the pipeline: the methods that `Pipeline::run` calls.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::archives::extract;
use crate::bail;
use crate::collection::{Collection, Mod, SourceKind, mod_count};
use crate::install::{install_mod, lowercase_textures, prune_to_plugins};
use crate::nexus::{CollectionArchive, CollectionRef, filename_from_url};
use crate::openmw_cfg::{OpenMWConfig, dedupe, import_ini_fallbacks};
use crate::textures::{report as report_textures, scan_missing_textures};
use crate::tools::{self};
use crate::util::{
    Context, Error, Result, ext_lower, file_name, hex, is_inside, load_json_or_default, md5sum, py_json, save_json,
    sorted_dir, split_ext, walk_files,
};

use super::plugins::{detect_groundcover, drop_missing_masters, needs_lua_records, plugins_by_name};
use super::{
    BASE_ARCHIVES, BASE_MASTERS, Current, Installed, LUMENAIRE_DEFAULTS, Manifest, Pipeline, SortMode, Step,
    collection_dir_name,
};

impl Pipeline {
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

    /// Deprecated (ADR 0007): a later version removes the clean step.
    pub fn clean(&self) -> Result<()> {
        log::warn!(
            "the clean step (tes3cmd, --clean) is deprecated, and a later version removes it. The delta step \
             already removes most dirty records. See docs/adr/0007-deprecate-clean.md"
        );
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

    pub(super) fn register(&self, content: &[&str], groundcover: &[&str]) -> Result<()> {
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
}

/// A hash of what decides the content of an installed mod. The format is the same as in older versions,
/// so that an upgrade does not install every mod again.
pub(super) fn spec_hash(module: &Mod, archive_md5: &str) -> String {
    let (choices, hashes) = &module.recorded;
    let spec = json!({"md5": archive_md5, "choices": choices, "hashes": hashes, "data": module.overrides.data});
    hex(&Sha256::digest(py_json(&spec).as_bytes()))[..16].to_string()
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
