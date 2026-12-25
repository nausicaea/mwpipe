//! The steps that get and install the mods: fetch, download and install. They use the Nexus client and the
//! downloads cache.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::archives::extract;
use crate::bail;
use crate::collection::{Mod, SourceKind, mod_count};
use crate::install::{install_mod, lowercase_textures, prune_to_plugins};
use crate::nexus::{CollectionArchive, CollectionRef, FileId, ModId, filename_from_url};
use crate::util::{
    Context, Error, Result, file_name, hex, is_inside, load_json_or_default, md5sum, save_json, sorted_dir, walk_files,
};

use super::{Current, Installed, Manifest, Pipeline, collection_dir_name};

impl Pipeline {
    pub fn fetch(&mut self, reference: &CollectionRef) -> Result<()> {
        let client = self.client()?;
        client.require_premium()?; // fail before downloading anything
        let CollectionArchive { url, revision, collection_name: name } = client.collection_archive(reference)?;
        let file = filename_from_url(&url, "x.7z");
        let suffix = Path::new(&file).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let archive = self.ws.settings.downloads_dir.join(format!("collection-{}-{revision}{suffix}", reference.slug));
        let previous = if archive.exists() { Some(md5sum(&archive)?) } else { None };
        client.download(&url, &archive, None)?; // always: Nexus edits a draft revision in place, so a cached copy goes stale
        if previous.is_some_and(|p| p != md5sum(&archive).unwrap_or_default()) {
            log::info!("collection {} revision {revision} changed upstream since the last run", reference.slug);
        }
        let target = self.ws.settings.state_dir.join("collections").join(format!("{}-{revision}", reference.slug));
        extract(&archive, &target, self.ws.settings.extract_limit)?;
        let mut manifests: Vec<PathBuf> =
            walk_files(&target).into_iter().filter(|p| file_name(p) == "collection.json").collect();
        manifests.sort_by_key(|p| p.components().count());
        let Some(manifest) = manifests.first() else {
            bail!("{} does not contain collection.json", file_name(&archive));
        };
        let dir = manifest.parent().unwrap_or(&target);
        let rel = dir.strip_prefix(&self.ws.settings.state_dir).unwrap_or(dir);
        let current = Current {
            slug: reference.slug.clone(),
            game: reference.game.clone(),
            revision,
            name: name.clone(),
            dir: rel.to_path_buf(),
            modlist: false,
        };
        save_json(&self.ws.current_file, &current)?;
        let count = mod_count(manifest)?;
        log::info!("collection {name:?} revision {revision}: {count} mods");
        Ok(())
    }

    pub fn download(&mut self) -> Result<()> {
        let current = self.ws.current()?;
        let game = if current.game.is_empty() { "morrowind".to_string() } else { current.game };
        let bundle_dir = self.ws.collection_dir()?.join("bundled");
        let mut missing = Vec::new();
        for module in self.ws.collection()?.mods {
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
                self.ws.settings.downloads_dir.display(),
                missing.join("\n")
            );
            if !self.ws.options.allow_missing {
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
                let ids = (
                    source.mod_id.as_ref().and_then(super::super::json::Id::as_u64).map(ModId),
                    source.file_id.as_ref().and_then(super::super::json::Id::as_u64).map(FileId),
                );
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
                let Some(dest) = self.new_download(module, &file_name(&bundled)) else { return Ok(()) };
                fs::copy(&bundled, &dest).ctx(&bundled)?;
                self.downloads.added();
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

    /// The path for a new archive in the downloads folder, or None with `--dry-run`. If a different file has the name,
    /// the key of the mod goes before the name: keep both files.
    fn new_download(&self, module: &Mod, name: &str) -> Option<PathBuf> {
        if self.ws.settings.dry_run {
            log::info!("[dry-run] would download {name}");
            return None;
        }
        let dest = self.ws.settings.downloads_dir.join(name);
        Some(if dest.exists() { dest.with_file_name(format!("{}-{name}", module.key())) } else { dest })
    }

    fn download_url(&mut self, module: &Mod, url: &str) -> Result<()> {
        let name = filename_from_url(url, &format!("{}.archive", module.key()));
        let Some(dest) = self.new_download(module, &name) else { return Ok(()) };
        let md5 = module.source.md5.as_deref();
        self.client()?.download(url, &dest, md5)?;
        self.downloads.added();
        Ok(())
    }

    pub fn install(&mut self) -> Result<()> {
        let current = self.ws.current()?;
        let manifest: Manifest = load_json_or_default(&self.ws.manifest_file)?;
        let mut installed: BTreeMap<String, Installed> = BTreeMap::new();
        let mods = self.ws.collection()?.data_order();
        let collection_dir = if current.name.is_empty() { current.slug } else { collection_dir_name(&current.name) };
        for module in &mods {
            let Some(archive) = self.find_archive(module)? else {
                if self.ws.options.allow_missing {
                    log::warn!("not installed (archive is missing): {}", module.name);
                    continue;
                }
                bail!("The archive for {} is missing. Run the download step.", module.name);
            };
            let spec = spec_hash(module, &self.downloads.md5(&archive)?);
            let key = module.key();
            if let Some(previous) = self.reuse_previous(&manifest, &key, &spec)? {
                installed.insert(key, previous);
                continue;
            }
            if module.has_patches {
                log::warn!("{}: mwpipe does not apply the binary patches from the collection", module.name);
            }
            log::info!("installing {}", module.name);
            if self.ws.settings.dry_run {
                continue;
            }
            let mod_dir = self.ws.settings.mods_dir.join(&collection_dir).join(module.dir_name());
            installed.insert(key, self.install_one(module, &archive, &mod_dir, spec)?);
            let mut all = manifest.clone();
            all.mods.extend(installed.clone());
            save_json(&self.ws.manifest_file, &all)?;
        }
        // Store the data order for `configure`. Remove the mods that are no longer in the collection.
        if !self.ws.settings.dry_run {
            let order = mods.iter().filter_map(|m| installed.get(&m.key())).flat_map(|e| e.roots.clone()).collect();
            save_json(&self.ws.manifest_file, &Manifest { order: Some(order), mods: installed })?;
        }
        Ok(())
    }

    /// The earlier install of a mod, if it has the same spec hash and its data folders exist. Then the mod needs no
    /// new install.
    fn reuse_previous(&self, manifest: &Manifest, key: &str, spec: &str) -> Result<Option<Installed>> {
        let Some(previous) = manifest.mods.get(key).filter(|p| p.spec == spec && p.roots.iter().all(|r| r.is_dir()))
        else {
            return Ok(None);
        };
        if self.ws.options.plugins_only && !self.ws.settings.dry_run {
            prune_to_plugins(&previous.roots)?; // also slims installs from before this existed
        }
        if self.ws.options.show_options && !previous.options.is_empty() {
            log::info!("{}", previous.options.join("\n")); // recorded when it was installed
        }
        Ok(Some(previous.clone()))
    }

    /// Extract the archive of a mod into `mod_dir`, with the options of the run.
    fn install_one(&self, module: &Mod, archive: &Path, mod_dir: &Path, spec: String) -> Result<Installed> {
        let mut hints = Vec::new();
        let roots = install_mod(
            module,
            archive,
            mod_dir,
            &self.ws.settings.cache_dir.join("scratch"),
            self.ws.options.show_options.then_some(&mut hints),
            self.ws.settings.extract_limit,
        )?;
        if !hints.is_empty() {
            log::info!("{}", hints.join("\n"));
        }
        if self.ws.options.plugins_only {
            prune_to_plugins(&roots)?;
        } else if self.ws.options.lowercase_dds {
            lowercase_textures(mod_dir)?;
        }
        Ok(Installed { name: module.name.clone(), spec, roots, options: hints })
    }
}

/// A hash of what decides the content of an installed mod: the archive, the FOMOD choices and the data folders.
/// The install step installs a mod again when the hash changes.
pub(super) fn spec_hash(module: &Mod, archive_md5: &str) -> String {
    let (choices, hashes) = &module.recorded;
    // a JSON array has a fixed order; the objects in the choices sort their keys
    let spec = serde_json::json!([archive_md5, choices, hashes, module.overrides.data]);
    hex(&Sha256::digest(spec.to_string().as_bytes()))[..16].to_string()
}
