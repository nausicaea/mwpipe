//! The voices step: generate Voices of Vvardenfell files for the lines that have none (see `crate::voices`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::bail;
use crate::openmw_cfg::OpenMWConfig;
use crate::settings::read_tts_keys;
use crate::util::{Align, Context, Reports, Result, Table, check_writable, ext_lower, file_name, sorted_dir};
use crate::voices::cloning::{self, CONSENT_VAR, Cloner, HttpCloner, Reference};
use crate::voices::config::{ORIGINAL, SKIP, Server, VoiceConfig};
use crate::voices::estimate::{self, Rate};
use crate::voices::generate::{
    Backend, HttpTts, Job, Keys, Speakers, Tts, apply, copy_again, needs_generation, output_dirs, pending, run_jobs,
};
use crate::voices::normalize::normalize_cache;
use crate::voices::records::{LoadOrder, read_load_order};
use crate::voices::transfer::{self, STDIO};
use crate::voices::{self, VOV_CONTENT, VOV_SCRIPT};

use super::Workspace;
use super::plugins::plugins_by_name;

mod preview;
mod references;

use references::{reference_hashes, references};

/// The files of the voices step in the state directory: the LocalAI voice profiles, the manifest of the voice
/// files, and the measured rate of the TTS service.
const PROFILES: &str = "voice-profiles.json";
const MANIFEST: &str = "voices.json";
const RATE: &str = "voices-rate.json";

impl Workspace {
    pub fn voices(&self, reports: &mut Reports) -> Result<()> {
        let (tts, cloner, consent) = self.http_services()?;
        self.voices_with(reports, &tts, &cloner, consent)
    }

    /// The clients for the servers of voices.toml, and the consent of the user (see `Services`).
    fn http_services(&self) -> Result<(HttpTts, HttpCloner, bool)> {
        let (_, keys) = self.voice_settings()?;
        let cloner = HttpCloner::new(keys.clone(), self.settings.state_dir.join(PROFILES));
        let consent = cloning::consent_given(std::env::var(CONSENT_VAR).ok().as_deref());
        Ok((HttpTts::new(keys), cloner, consent))
    }

    /// Set the peak of the files in the cache to −1 dBFS one time, and copy the changed files to the voices
    /// directory again (`voices normalize`, ADR-0019). This command does not use a TTS service.
    pub fn normalize_voices(&self) -> Result<()> {
        let cache = self.settings.cache_dir.join("voices");
        let dry_run = self.settings.dry_run;
        let result = normalize_cache(&cache, dry_run)?;
        if let Some((name, err)) = result.failed.first() {
            log::warn!(
                "voices: {} files in the cache stay as they are, because they are not MP3 files that mwpipe can \
                 read (for example {name}: {err})",
                result.failed.len()
            );
        }
        let (changed, kept) = (result.changed.len(), result.kept);
        if dry_run {
            log::info!("[dry-run] voices: would normalize {changed} files, {kept} files have the correct peak");
            return Ok(());
        }
        let out_dir = self.settings.voices_dir();
        let copied = copy_again(&cache, &out_dir, &self.settings.state_dir.join(MANIFEST), &result.changed)?;
        log::info!(
            "voices: normalized {changed} files in the cache, {kept} files have the correct peak, {copied} files \
             copied again to {}",
            out_dir.display()
        );
        Ok(())
    }

    /// Remove all LocalAI voice profiles on the servers of `[tts]` (`voices purge-profiles`).
    pub fn purge_voice_profiles(&self) -> Result<()> {
        let (vcfg, keys) = self.voice_settings()?;
        let cloner = HttpCloner::new(keys, self.settings.state_dir.join(PROFILES));
        let count = cloner.purge(&vcfg, self.settings.dry_run)?;
        if !self.settings.dry_run {
            log::info!("voices: removed {count} LocalAI voice profiles in total");
        }
        Ok(())
    }

    /// voices.toml and the keys of its TTS servers.
    fn voice_settings(&self) -> Result<(VoiceConfig, Keys)> {
        let vcfg = VoiceConfig::load(&self.settings.config_dir.join("voices.toml"))?;
        let names: Vec<String> = vcfg.tts.servers.iter().map(|s| s.name.clone()).collect();
        let keys = read_tts_keys()?.for_servers(&names);
        Ok((vcfg, keys))
    }

    /// `consent`: the user allows mwpipe to give clips of the game voices to the TTS service, to clone them.
    pub(super) fn voices_with(
        &self,
        reports: &mut Reports,
        tts: &dyn Tts,
        cloner: &dyn Cloner,
        consent: bool,
    ) -> Result<()> {
        self.make_voices(reports, Some(Services { tts, cloner, consent }))
    }

    /// Write the generated voices to a ZIP file (`-`: stdout), for `voices import` on another computer.
    pub fn export_voices(&self, dest: &str) -> Result<()> {
        let (manifest, cache) = (self.settings.state_dir.join(MANIFEST), self.settings.cache_dir.join("voices"));
        let config = self.settings.config_dir.join("voices.toml");
        if self.settings.dry_run {
            let count = transfer::export(&manifest, &cache, &config, std::io::Cursor::new(Vec::new()))?;
            log::info!("[dry-run] voices: {count} files to export");
            return Ok(());
        }
        let count = if dest == STDIO {
            // a ZIP file needs a seekable output: write it to a temporary file first
            fs::create_dir_all(&self.settings.cache_dir).ctx(&self.settings.cache_dir)?;
            let mut tmp = tempfile::tempfile_in(&self.settings.cache_dir).ctx(&self.settings.cache_dir)?;
            let count = transfer::export(&manifest, &cache, &config, &mut tmp)?;
            tmp.seek(SeekFrom::Start(0))?;
            let mut stdout = std::io::stdout().lock();
            std::io::copy(&mut tmp, &mut stdout)?;
            stdout.flush()?;
            count
        } else {
            let path = Path::new(dest);
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let tmp = tempfile::NamedTempFile::new_in(parent).ctx(parent)?;
            let count = transfer::export(&manifest, &cache, &config, tmp.as_file())?;
            tmp.persist(path).map_err(|err| crate::util::Error::new(format!("{}: {}", path.display(), err.error)))?;
            count
        };
        log::info!("voices: {count} files exported");
        Ok(())
    }

    /// Put the voices of a ZIP file of `voices export` (`-`: stdin) into the cache. Then put the files of the
    /// cache into the voices directory, as the voices step does, but make no new files.
    pub fn import_voices(&self, reports: &mut Reports, source: &str) -> Result<()> {
        self.settings.ensure_dirs()?;
        let limit = self.settings.extract_limit;
        let file = if source == STDIO {
            // a ZIP file needs a seekable input: read stdin into a temporary file first
            let mut tmp = tempfile::tempfile_in(&self.settings.cache_dir).ctx(&self.settings.cache_dir)?;
            let size = std::io::copy(&mut std::io::stdin().lock().take(limit + 1), &mut tmp)?;
            if size > limit {
                bail!("The import is larger than the limit (--extract-limit).");
            }
            tmp.seek(SeekFrom::Start(0))?;
            tmp
        } else {
            fs::File::open(source).ctx(Path::new(source))?
        };
        let cache = self.settings.cache_dir.join("voices");
        let imported = transfer::import(file, &cache, limit, self.settings.dry_run)?;
        let verb = if self.settings.dry_run { "[dry-run] voices: would import" } else { "voices: imported" };
        log::info!("{verb} {} files, {} files were in the cache already", imported.added, imported.known);
        if imported.skipped > 0 {
            log::warn!("voices: {} entries of the import are not voice files of mwpipe", imported.skipped);
        }
        let config = self.settings.config_dir.join("voices.toml");
        if let Some(exported) = imported.config
            && fs::read_to_string(&config).is_ok_and(|local| local != exported)
        {
            log::warn!(
                "voices: the voices.toml of the export is not the same as {}. Files of other voices or texts \
                 have no audio here.",
                config.display()
            );
        }
        self.make_voices(reports, None)
    }

    /// The voices step. `services: None`: make no new files, use only the files in the cache.
    fn make_voices(&self, reports: &mut Reports, services: Option<Services>) -> Result<()> {
        let mut cfg = self.load_cfg()?;
        let out_dir = self.settings.voices_dir();
        let data_dirs = self.game_dirs(&cfg)?;
        let inputs = self.voice_jobs(reports, &cfg, &data_dirs)?;
        let rate_file = self.settings.state_dir.join(RATE);
        if self.settings.dry_run {
            if services.is_some() {
                let selection = voices::generate::select(&inputs.jobs, &inputs.vcfg, &inputs.cache);
                log::info!("[dry-run] voices: would make {}", selection.describe(&inputs.jobs));
                inputs.estimate(reports, Rate::load(&rate_file)?.as_ref());
            }
            log::info!("[dry-run] voices: no files generated");
            return Ok(());
        }
        let failed = match services {
            Some(services) => {
                // the run can take hours: find a write error now, not after the work of the TTS service
                check_writable(&inputs.cache, &[])?;
                check_writable(&self.settings.state_dir, &[PROFILES, MANIFEST, RATE])?;
                check_writable(&out_dir, &[])?;
                let (failed, measured) = inputs.generate(services)?;
                let rate = match measured {
                    Some(rate) => {
                        rate.save(&rate_file)?;
                        Some(rate)
                    }
                    None => Rate::load(&rate_file)?,
                };
                inputs.estimate(reports, rate.as_ref());
                failed
            }
            None => Vec::new(),
        };
        let (placed, removed) = apply(&inputs.jobs, &inputs.cache, &out_dir, &self.settings.state_dir.join(MANIFEST))?;
        log::info!("voices: {placed} files in {}, {removed} old files removed", out_dir.display());
        report_result(inputs.jobs.len(), placed, &failed, services.is_none());
        // one data directory for each source, with the highest priority
        let data: Vec<PathBuf> = data_dirs.into_iter().chain(output_dirs(&out_dir)).collect();
        if cfg.data != data {
            cfg.data = data;
            self.save_cfg(&cfg)?;
        }
        Ok(())
    }

    /// The data directories without the output of the voices step. Stop if none has VoV.
    fn game_dirs(&self, cfg: &OpenMWConfig) -> Result<Vec<PathBuf>> {
        let out_dir = self.settings.voices_dir();
        let data_dirs: Vec<PathBuf> = cfg.data.iter().filter(|d| !d.starts_with(&out_dir)).cloned().collect();
        check_vov(cfg, &data_dirs)?;
        Ok(data_dirs)
    }

    /// Read the plugins of the load order and the references, and calculate the files to make. Stop if
    /// voices.toml gives no voice for some files.
    fn voice_jobs(&self, reports: &mut Reports, cfg: &OpenMWConfig, data_dirs: &[PathBuf]) -> Result<Inputs> {
        let scan = self.scan_voices(cfg, data_dirs)?;
        let (jobs, removed) = scan.jobs(reports)?;
        voices::report(reports, &scan.plan, &jobs);
        voices::report_changed(reports, &scan.plan);
        voices::report_macros(reports, &removed);
        for text in voices::unused_overrides(&scan.order, &scan.vcfg) {
            log::warn!(
                "voices: [overrides] of voices.toml has {text:?}, but no line of the load order has this text. Use the \
                 full text of the line as the plugin gives it. A mod can change the text of a line"
            );
        }
        let unused = voices::unused_dictionaries(&scan.vcfg, &jobs);
        if !unused.is_empty() {
            log::warn!(
                "voices: [pronunciation] of voices.toml has {}, but no file of this run is for this speaker. Use a race, \
                 \"race/sex\", \"creature\", or the ID of an actor that has a voice of its own",
                unused.join(", ")
            );
        }
        Ok(self.inputs(scan, jobs))
    }

    /// Read the plugins of the load order and the references, and calculate the plan.
    fn scan_voices(&self, cfg: &OpenMWConfig, data_dirs: &[PathBuf]) -> Result<Scan> {
        let mut vcfg = VoiceConfig::load(&self.settings.config_dir.join("voices.toml"))?;
        let available = plugins_by_name(data_dirs);
        let plugins: Vec<PathBuf> = cfg
            .content
            .iter()
            .filter_map(|c| available.get(&c.to_lowercase()))
            .filter(|p| matches!(ext_lower(p).as_str(), "esm" | "esp" | "omwaddon" | "omwgame"))
            .cloned()
            .collect();
        let archives = archives(&cfg.archives, data_dirs);

        log::info!("voices: reading {} plugins", plugins.len());
        let order = read_load_order(&plugins)?;
        check_plugins(&order, &vcfg)?;
        report_actors(&order);
        let (references, copies) = references(&order, &mut vcfg, data_dirs, &archives)?;
        let hashes = reference_hashes(&references, &copies);
        let base =
            if vcfg.lines.regenerate_changed { voices::base_texts(&available, &cfg.content)? } else { HashMap::new() };
        let plan = voices::plan(&order, &voices::voice_index(data_dirs, &archives), &vcfg, &base);
        Ok(Scan { vcfg, references, hashes, order, plan })
    }

    /// The jobs of a scan, with the settings and the references that make them.
    fn inputs(&self, scan: Scan, jobs: IndexMap<voices::Dir, Job>) -> Inputs {
        Inputs { vcfg: scan.vcfg, references: scan.references, jobs, cache: self.settings.cache_dir.join("voices") }
    }
}

/// The load order, the settings with the voices of the references, and the plan of the files.
struct Scan {
    vcfg: VoiceConfig,
    /// The reference clips of the voice `original`, by reference name.
    references: BTreeMap<String, Reference>,
    hashes: voices::ReferenceHashes,
    order: LoadOrder,
    plan: voices::Plan,
}

impl Scan {
    /// The jobs of the plan, and the text macros that have no value. Stop if voices.toml gives no voice for some
    /// files.
    fn jobs(&self, reports: &mut Reports) -> Result<(IndexMap<voices::Dir, Job>, voices::RemovedMacros)> {
        let (jobs, mut missing, skipped, removed) =
            voices::make_jobs(&self.plan, &self.order, &self.vcfg, &self.hashes);
        report_skipped(reports, &skipped);
        if let Some(creature) = missing.remove("creature") {
            log::info!(
                "voices: {} creature lines skipped (set 'creature' in [voices], or the creature in [actors])",
                creature.len()
            );
        }
        check_missing(&missing)?;
        Ok((jobs, removed))
    }
}

/// Stop if `plugins` in `[lines]` has a name that is not a source of the load order, else log the selection.
fn check_plugins(order: &LoadOrder, vcfg: &VoiceConfig) -> Result<()> {
    let unknown = voices::unknown_plugins(order, vcfg);
    if !unknown.is_empty() {
        bail!(
            "plugins in [lines] of voices.toml has {}, but no dialogue line of the load order comes first from it. \
             Use the file name of a plugin in openmw.cfg that adds dialogue lines",
            unknown.join(", ")
        );
    }
    if !vcfg.lines.plugins.is_empty() {
        log::info!("voices: only the lines of these sources: {}", vcfg.lines.plugins.join(", "));
    }
    Ok(())
}

/// Report the files that the voice `skip` removes, for each race and sex.
fn report_skipped(reports: &mut Reports, skipped: &BTreeMap<String, usize>) {
    if skipped.is_empty() {
        return;
    }
    let total: usize = skipped.values().sum();
    let title = format!("voices: {total} files skipped, because voices.toml gives them the voice \"{SKIP}\"");
    reports.write("voices.skipped", &title, skipped, || {
        let mut table = Table::new(&[("race/sex", Align::Left), ("files", Align::Right)]);
        for (name, files) in skipped {
            table.row([name.clone(), files.to_string()]);
        }
        table.render()
    });
}

/// Stop if no data directory has VoV. Warn if VoV is not in the load order.
fn check_vov(cfg: &OpenMWConfig, data_dirs: &[PathBuf]) -> Result<()> {
    if voices::find_vov(data_dirs).is_none() {
        bail!(
            "The voices step needs Kezyma's Voices of Vvardenfell, but no data= directory has {VOV_SCRIPT}. \
             Add VoV to the collection, or do not run the voices step."
        );
    }
    if !cfg.content.iter().any(|c| c.eq_ignore_ascii_case(VOV_CONTENT)) {
        log::warn!("voices: {VOV_CONTENT} is not in content=, thus OpenMW does not run VoV");
    }
    Ok(())
}

/// Warn about the files that have no audio: `failed` has the texts that the TTS service did not make. `offline`:
/// the step had no TTS service (`voices import`).
fn report_result(jobs: usize, placed: usize, failed: &[String], offline: bool) {
    if !failed.is_empty() {
        // one text can be the audio of many files: count the files, not the texts
        log::warn!(
            "voices: {} files have no audio, because {} texts failed. Run the step again to try them again.",
            jobs - placed,
            failed.len()
        );
    } else if offline && placed < jobs {
        log::warn!(
            "voices: {} files have no audio in the cache. Export the voices again on the computer that made \
             them, after it ran the voices step for this collection and voices.toml.",
            jobs - placed
        );
    }
}

/// The files to make, with the settings and the references that make them.
struct Inputs {
    vcfg: VoiceConfig,
    /// The reference clips of the voice `original`, by reference name.
    references: BTreeMap<String, Reference>,
    jobs: IndexMap<voices::Dir, Job>,
    /// The audio cache of the voices step.
    cache: PathBuf,
}

impl Inputs {
    /// Log the estimated time of the texts that are not in the cache.
    fn estimate(&self, reports: &mut Reports, rate: Option<&Rate>) {
        let todo: Vec<&Job> = pending(&self.jobs, &self.cache).into_values().collect();
        estimate::report(reports, rate, &self.vcfg.tts.model, &todo);
    }

    /// Make the missing audio with the servers that answer. Return the texts that failed. With more cloned
    /// voices than `max_profiles` of `[cloning]`, make the lines in groups of voices, one group after the other.
    fn generate(&self, services: Services) -> Result<(Vec<String>, Option<Rate>)> {
        let Services { tts, cloner, consent } = services;
        if !needs_generation(&self.jobs, &self.cache) {
            return run_jobs(&self.jobs, &self.vcfg, &self.cache, tts, &[]);
        }
        let servers = live_servers(tts, &self.vcfg)?;
        let groups = self.groups(consent)?;
        if groups.len() > 1 {
            log::info!(
                "voices: {} cloned voices, more than max_profiles ({}) in [cloning]: the step makes the lines in {} \
                 groups of voices",
                groups.iter().map(Vec::len).sum::<usize>(),
                self.vcfg.cloning.max_profiles,
                groups.len()
            );
        }
        let selected: HashSet<&str> =
            voices::generate::select(&self.jobs, &self.vcfg, &self.cache).jobs().map(|job| job.key.as_str()).collect();
        let cloned: HashSet<&str> = groups.iter().flatten().map(String::as_str).collect();
        let (mut failed, mut rates) = (Vec::new(), Vec::new());
        for (n, group) in groups.iter().enumerate() {
            if groups.len() > 1 {
                log::info!("voices: group {} of {}: {} cloned voices", n + 1, groups.len(), group.len());
            }
            cloner.new_group();
            let mut backends = Vec::new();
            for server in &servers {
                let speakers = self.speakers(cloner, server, group)?;
                backends.push(Backend { server: server.clone(), speakers });
            }
            // the first group also makes the voices that are not cloned. Keep the files in the cache (they show
            // the voices that work) and the texts of the selection (thus `limit` of [lines] is for all groups).
            let in_group = |job: &Job| {
                let voice = job.voice.as_str();
                (group.iter().any(|v| v == voice) || (n == 0 && !cloned.contains(voice)))
                    && (selected.contains(job.key.as_str()) || voices::generate::cached(&self.cache, job).is_file())
            };
            let jobs: Cow<IndexMap<voices::Dir, Job>> = if groups.len() == 1 {
                Cow::Borrowed(&self.jobs)
            } else {
                Cow::Owned(
                    self.jobs.iter().filter(|(_, job)| in_group(job)).map(|(k, j)| (k.clone(), j.clone())).collect(),
                )
            };
            let (group_failed, rate) = run_jobs(&jobs, &self.vcfg, &self.cache, tts, &backends)?;
            failed.extend(group_failed);
            rates.extend(rate);
        }
        Ok((failed, Rate::combine(&rates)))
    }

    /// The cloned voices that have lines to make, in groups of at most `max_profiles` of `[cloning]`. One empty
    /// group if there are none. Stop if the user did not give the consent.
    fn groups(&self, consent: bool) -> Result<Vec<Vec<String>>> {
        let prefix = format!("{ORIGINAL}:");
        let selection = voices::generate::select(&self.jobs, &self.vcfg, &self.cache);
        let mut todo: Vec<String> = selection
            .jobs()
            .filter(|job| job.voice.strip_prefix(&prefix).is_some_and(|name| self.references.contains_key(name)))
            .map(|job| job.voice.clone())
            .collect();
        todo.sort();
        todo.dedup();
        if todo.is_empty() {
            return Ok(vec![Vec::new()]);
        }
        if !consent {
            bail!(
                "The voice '{ORIGINAL}' clones the voices of the game: mwpipe gives clips of them to your TTS \
                 service. If you have the right to do this, set {CONSENT_VAR}=yes in .env, then run the step \
                 again. Or set other voices in voices.toml."
            );
        }
        Ok(todo.chunks(self.vcfg.cloning.group_size()).map(<[String]>::to_vec).collect())
    }

    /// The speakers of the cloned voices of a group: give their references to the TTS service.
    fn speakers(&self, cloner: &dyn Cloner, server: &Server, group: &[String]) -> Result<Speakers> {
        let prefix = format!("{ORIGINAL}:");
        let mut speakers = Speakers::new();
        for voice in group {
            let Some(reference) = voice.strip_prefix(&prefix).and_then(|name| self.references.get(name)) else {
                continue;
            };
            speakers.insert(voice.clone(), cloner.speaker(&self.vcfg, server, reference)?);
        }
        Ok(speakers)
    }
}

/// The services that make the missing files of the voices step.
#[derive(Clone, Copy)]
struct Services<'a> {
    tts: &'a dyn Tts,
    cloner: &'a dyn Cloner,
    /// The user allows mwpipe to give clips of the game voices to the TTS service, to clone them.
    consent: bool,
}

/// The servers of voices.toml that answer. Stop if no server answers.
fn live_servers(tts: &dyn Tts, vcfg: &VoiceConfig) -> Result<Vec<Server>> {
    let mut live = Vec::new();
    let mut errors = Vec::new();
    for server in &vcfg.tts.servers {
        match tts.check(server) {
            Ok(()) => live.push(server.clone()),
            Err(err) => errors.push(err.to_string()),
        }
    }
    match (live.is_empty(), errors.len()) {
        (true, 1) => bail!("{}", errors[0]),
        (true, _) => bail!("No TTS server answers:\n  {}", errors.join("\n  ")),
        (false, _) => {
            for err in &errors {
                log::warn!("voices: {err}. The other servers make the lines.");
            }
            Ok(live)
        }
    }
}

/// The BSAs of `archives` (fallback-archive= of openmw.cfg) in the data directories.
fn archives(archives: &[String], data_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let wanted: HashSet<String> = archives.iter().map(|a| a.to_lowercase()).collect();
    data_dirs
        .iter()
        .filter(|d| d.is_dir())
        .flat_map(|d| sorted_dir(d))
        .filter(|p| p.is_file() && wanted.contains(&file_name(p).to_lowercase()))
        .collect()
}

/// Log the NPCs and creatures that scripts can move, and the ones that are not in the game world.
fn report_actors(order: &LoadOrder) {
    let mut moving: Vec<&String> =
        order.moving.iter().filter(|a| order.npcs.contains_key(*a) || order.creatures.contains(*a)).collect();
    moving.sort();
    log::info!(
        "voices: scripts can move {} NPCs and creatures to other cells; they can say lines of all cells",
        moving.len()
    );
    for actor in &moving {
        let source = order.move_sources.get(*actor).map(String::as_str).unwrap_or("?");
        log::debug!("voices: {source} can move {actor}");
    }
    let mut absent: Vec<&String> = order.npcs.keys().chain(&order.creatures).filter(|a| !order.in_world(a)).collect();
    absent.sort();
    if !absent.is_empty() {
        log::info!(
            "voices: {} NPCs and creatures are not in the game world (no reference in a cell, no script, no \
             leveled list), thus no lines for them",
            absent.len()
        );
        log::debug!(
            "voices: not in the game world: {}",
            absent.iter().map(|a| a.as_str()).collect::<Vec<_>>().join(", ")
        );
    }
}

/// Stop if voices.toml gives no voice for some targets. `missing`: voice -> the targets that need it.
fn check_missing(missing: &BTreeMap<String, Vec<String>>) -> Result<()> {
    if missing.is_empty() {
        return Ok(());
    }
    let lines: Vec<String> = missing
        .iter()
        .map(|(name, paths)| format!("  {name}: {} files, for example {}", paths.len(), paths[0]))
        .collect();
    bail!(
        "These voices are missing. Add them to [voices] or [actors] of voices.toml, or set 'default'. \
         '{ORIGINAL}' needs voice files of the game for that race and sex or character. To make no files for a \
         race, set it to '{SKIP}' (for example \"t_val_imga\" = \"{SKIP}\" for both sexes):\n{}",
        lines.join("\n")
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openmw_cfg::OpenMWConfig;
    use crate::pipeline::{Manifest, Options, Pipeline, Step};
    use crate::settings::Settings;
    use crate::testutil::{capture_detailed_reports, capture_reports, no_reports};
    use crate::testutil::{dir, settings, touch};
    use crate::util::{capture_logs, walk_files};
    use crate::voices::audio::tests::TONE;
    use crate::voices::cloning::tests::FakeCloner;
    use crate::voices::generate::tests::FakeTts;
    use crate::voices::records::tests::{cell, dial, info, npc, plugin};
    use rstest::rstest;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    #[rstest]
    #[case::all_answer(&[], Ok(&["tts", "b"][..]))]
    #[case::one_down(&["b"], Ok(&["tts"][..]))]
    #[case::only_server_down_keeps_the_message(&["tts"], Ok(&["b"][..]))]
    #[case::all_down(&["tts", "b"], Err("No TTS server answers"))]
    fn only_servers_that_answer_make_lines(
        #[case] down: &[&str],
        #[case] expected: std::result::Result<&[&str], &str>,
    ) {
        let vcfg =
            VoiceConfig::parse("[tts]\nendpoint = \"http://tts/v1\"\n[[tts.servers]]\nendpoint = \"http://b/v1\"\n")
                .unwrap();
        let tts = FakeTts { down: down.iter().map(ToString::to_string).collect(), ..FakeTts::default() };
        let (result, _) = crate::util::capture_logs(|| live_servers(&tts, &vcfg));
        match (result, expected) {
            (Ok(live), Ok(names)) => assert_eq!(live.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), names),
            (Err(err), Err(text)) => assert!(err.to_string().contains(text), "{err}"),
            (got, _) => panic!("{got:?}"),
        }
    }

    /// The tests make all lines, not only the greetings of the defaults.
    const LINES: &str = "[lines]\ngreetings_only = false\nplayer_ranks = true\n";
    pub(super) const CONFIG: &str = "[lines]\ngreetings_only = false\nplayer_ranks = true\n[tts]\nendpoint = \"http://tts/v1\"\n[voices]\ndefault = \"n\"\n";

    /// Morrowind.esm with lines 1 and 2, VoV with files for both, and a mod that changes line 2 and adds line 3.
    pub(super) fn setup(dir: &Path) -> Settings {
        let s = settings(dir);
        s.ensure_dirs().unwrap();
        touch(&s.config_dir.join("voices.toml"), CONFIG.as_bytes());
        let nord = [(b"RNAM", "Nord")];
        plugin(
            &s.morrowind_data.join("Morrowind.esm"),
            &[
                dial("t", 0),
                info("1", "Hello.", -1, &nord),
                info("2", "Bye.", -1, &nord),
                npc("a", "Nord", false, "", ""),
                cell("Balmora", None, "", &["a"]),
            ],
        );
        let vov = s.mods_dir.join("VoV");
        for file in
            ["scripts/AIVoices/player.lua", VOV_CONTENT, "Sound/Vo/AIV/nord/m/1.mp3", "Sound/Vo/AIV/nord/m/2.mp3"]
        {
            touch(&vov.join(file), b"");
        }
        let changed = [dial("t", 0), info("2", "Goodbye.", -1, &nord), info("3", "New line.", -1, &nord)];
        plugin(&s.mods_dir.join("Mod/Mod.esp"), &changed);
        write_cfg(&s, &["Mod"]);
        s
    }

    fn write_cfg(s: &Settings, mods: &[&str]) {
        let mut cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        cfg.data = [s.morrowind_data.clone(), s.mods_dir.join("VoV")]
            .into_iter()
            .chain(mods.iter().map(|m| s.mods_dir.join(m)))
            .chain([s.generated_dir.clone()])
            .collect();
        cfg.content = ["Morrowind.esm", VOV_CONTENT, "Mod.esp"].map(String::from).to_vec();
        cfg.save(&s.openmw_cfg, None).unwrap();
    }

    pub(super) fn run(s: &Settings, tts: &FakeTts) -> Result<()> {
        run_with(s, tts, &FakeCloner::default(), true)
    }

    fn run_with(s: &Settings, tts: &FakeTts, cloner: &FakeCloner, consent: bool) -> Result<()> {
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.voices_with(&mut no_reports(), tts, cloner, consent)).0
    }

    /// The files of the voices step below Sound/Vo/AIV, for all sources, sorted.
    pub(super) fn output(s: &Settings) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = output_dirs(&s.voices_dir())
            .iter()
            .flat_map(|dir| {
                let base = dir.join("Sound/Vo/AIV");
                walk_files(&base)
                    .iter()
                    .map(|p| (p.strip_prefix(&base).unwrap().display().to_string(), fs::read_to_string(p).unwrap()))
                    .collect::<Vec<_>>()
            })
            .collect();
        files.sort();
        files
    }

    /// The data= lines of the voices step, as names below the output directory.
    fn voice_data(s: &Settings) -> Vec<String> {
        let data = OpenMWConfig::load(&s.openmw_cfg).unwrap().data;
        data.iter().filter_map(|d| d.strip_prefix(s.voices_dir()).ok()).map(|d| d.display().to_string()).collect()
    }

    #[rstest]
    fn makes_new_and_changed_lines_and_removes_old_files(dir: TempDir) {
        let s = setup(dir.path());
        let tts = FakeTts::default();
        run(&s, &tts).unwrap();
        let expected = [("nord/m/2.mp3", "Goodbye."), ("nord/m/3.mp3", "New line.")];
        assert_eq!(output(&s), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        // line 2 is from Morrowind.esm (Mod.esp changes it), line 3 from Mod.esp: the sources are the last data=
        assert_eq!(voice_data(&s), ["Mod.esp.voices", "Morrowind.esm.voices"]);
        let data = OpenMWConfig::load(&s.openmw_cfg).unwrap().data;
        assert!(data[data.len() - 2..].iter().all(|d| d.starts_with(s.voices_dir())));
        assert!(s.voices_dir().join("Morrowind.esm.voices/Sound/Vo/AIV/nord/m/2.mp3").is_file());
        assert!(s.voices_dir().join("Mod.esp.voices/Sound/Vo/AIV/nord/m/3.mp3").is_file());

        // a second run uses the cache
        tts.calls.lock().unwrap().clear();
        run(&s, &tts).unwrap();
        assert!(tts.calls.lock().unwrap().is_empty());

        // a voice pack now has line 3: the step removes its own file
        touch(&s.mods_dir.join("Pack/Sound/Vo/AIV/nord/m/3.mp3"), b"");
        write_cfg(&s, &["Mod", "Pack"]);
        run(&s, &tts).unwrap();
        assert_eq!(output(&s), [("nord/m/2.mp3".to_string(), "Goodbye.".to_string())]);
    }

    #[rstest]
    fn overrides_replace_the_texts_and_the_log_names_the_unused_ones(dir: TempDir) {
        let s = setup(dir.path());
        run(&s, &FakeTts::default()).unwrap();
        // a mod changed line 2 from "Bye." to "Goodbye."
        let config = format!("{CONFIG}[overrides]\n\"New line.\" = \"Spoken.\"\n\"Bye.\" = \"See you.\"\n");
        touch(&s.config_dir.join("voices.toml"), config.as_bytes());
        let tts = FakeTts::default();
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let (result, logs) = capture_logs(|| ws.voices_with(&mut no_reports(), &tts, &FakeCloner::default(), true));
        result.unwrap();
        // the other line comes from the cache
        assert_eq!(*tts.calls.lock().unwrap(), [("n".to_string(), "Spoken.".to_string())]);
        let expected = [("nord/m/2.mp3", "Goodbye."), ("nord/m/3.mp3", "Spoken.")];
        assert_eq!(output(&s), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        let unused: Vec<&String> = logs.iter().map(|(_, m)| m).filter(|m| m.contains("[overrides]")).collect();
        assert!(unused.len() == 1 && unused[0].contains("\"Bye.\""), "{unused:?}");
    }

    /// A zip archive with binary files.
    fn zip(path: &Path, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        use std::io::Write as _;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, bytes) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        touch(path, &zip.finish().unwrap().into_inner())
    }

    /// Run the install step and point the data= line of Mod.esp to the folder that the install step made.
    fn install(s: &Settings) -> Vec<(log::Level, String)> {
        let mut pipe = Pipeline::new(s.clone(), Options::default()).unwrap();
        let (result, logs) = capture_logs(|| pipe.run(&[Step::Install], None, &mut no_reports()));
        result.unwrap();
        let manifest: Manifest = crate::util::load_json(&s.state_dir.join("manifest.json")).unwrap().unwrap();
        let mut cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        cfg.data = [s.morrowind_data.clone(), s.mods_dir.join("VoV")]
            .into_iter()
            .chain(manifest.mods.values().flat_map(|m| m.roots.clone()))
            .chain([s.generated_dir.clone()])
            .collect();
        cfg.save(&s.openmw_cfg, None).unwrap();
        logs
    }

    /// A new install of all mods (for example, after a change of the spec hash) gives the same plugins. Thus the
    /// voices step uses its cache and does not send a line to the TTS server again.
    #[rstest]
    fn a_new_install_of_the_mods_makes_no_new_lines(dir: TempDir) {
        let s = setup(dir.path());
        // Mod.esp comes from the archive of a collection, not from a folder that the test made
        let esp = fs::read(s.mods_dir.join("Mod/Mod.esp")).unwrap();
        fs::remove_dir_all(s.mods_dir.join("Mod")).unwrap();
        let archive = zip(&s.downloads_dir.join("Mod.zip"), &[("Mod.esp", &esp)]);
        let coll_dir = s.state_dir.join("collections/test-1");
        crate::testutil::write_json(
            &coll_dir.join("collection.json"),
            &serde_json::json!({
                "info": {"name": "Test"},
                "mods": [{"name": "Mod", "source": {"type": "nexus", "modId": 1, "fileId": 2,
                                                    "md5": crate::util::md5sum(&archive).unwrap()}}],
            }),
        );
        crate::testutil::write_json(
            &s.state_dir.join("current.json"),
            &serde_json::json!({"slug": "test", "game": "morrowind", "revision": 1, "name": "Test",
                                "dir": coll_dir.display().to_string()}),
        );
        install(&s);
        let tts = FakeTts::default();
        run(&s, &tts).unwrap();
        assert_eq!(tts.calls.lock().unwrap().len(), 2);
        let before = output(&s);

        // the spec hash of an older version: the install step installs the mod again
        let manifest_file = s.state_dir.join("manifest.json");
        let mut manifest: Manifest = crate::util::load_json(&manifest_file).unwrap().unwrap();
        for module in manifest.mods.values_mut() {
            module.spec = "0123456789abcdef".to_string();
        }
        crate::util::save_json(&manifest_file, &manifest).unwrap();
        let logs = install(&s);
        assert!(logs.iter().any(|(_, m)| m.ends_with("installing Mod")), "{logs:?}");

        tts.calls.lock().unwrap().clear();
        run(&s, &tts).unwrap();
        assert!(tts.calls.lock().unwrap().is_empty());
        assert_eq!(output(&s), before);
    }

    /// The output of `setup` on computer A, exported and imported on computer B.
    #[rstest]
    fn plugins_make_only_the_lines_of_their_sources(dir: TempDir) {
        let s = setup(dir.path());
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("[tts]", "plugins = [\"mod.ESP\"]\n[tts]")).unwrap();
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(output(&s), [("nord/m/3.mp3".to_string(), "New line.".to_string())]);
        assert_eq!(voice_data(&s), ["Mod.esp.voices"]);
    }

    #[rstest]
    fn import_puts_the_voices_of_an_export_into_place_without_tts(dir: TempDir) {
        let a = setup(&dir.path().join("a"));
        run(&a, &FakeTts::default()).unwrap();
        // FakeTts gives the text as audio: make it MP3 for the import
        for file in walk_files(&a.cache_dir.join("voices")) {
            let audio = fs::read(&file).unwrap();
            fs::write(&file, [b"ID3 ".as_slice(), &audio].concat()).unwrap();
        }
        let zip = dir.path().join("voices.zip");
        let ws = |s: &Settings| Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws(&a).export_voices(zip.to_str().unwrap())).0.unwrap();

        let mut b = setup(&dir.path().join("b"));
        b.dry_run = true;
        capture_logs(|| ws(&b).import_voices(&mut no_reports(), zip.to_str().unwrap())).0.unwrap();
        assert!(output(&b).is_empty() && !b.cache_dir.join("voices").exists());
        b.dry_run = false;
        let (result, logs) = capture_logs(|| ws(&b).import_voices(&mut no_reports(), zip.to_str().unwrap()));
        result.unwrap();
        let expected = [("nord/m/2.mp3", "ID3 Goodbye."), ("nord/m/3.mp3", "ID3 New line.")];
        assert_eq!(output(&b), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(voice_data(&b), ["Mod.esp.voices", "Morrowind.esm.voices"]);
        assert!(!logs.iter().any(|(_, line)| line.contains("no audio")), "{logs:?}");

        // B has a line that A did not make: the import places the other files and names the gap
        let changed = [dial("t", 0), info("2", "Goodbye.", -1, &[(b"RNAM", "Nord")]), info("4", "Other.", -1, &[])];
        plugin(&b.mods_dir.join("Mod/Mod.esp"), &changed);
        let (result, logs) = capture_logs(|| ws(&b).import_voices(&mut no_reports(), zip.to_str().unwrap()));
        result.unwrap();
        assert_eq!(output(&b).len(), 1);
        assert!(logs.iter().any(|(_, line)| line.contains("1 files have no audio in the cache")), "{logs:?}");
    }

    /// `voices normalize` sets the peak of the cache files and copies them to the voices directory again.
    #[rstest]
    fn normalize_changes_the_cache_and_the_voices_directory(dir: TempDir) {
        let s = setup(dir.path());
        run(&s, &FakeTts::default()).unwrap();
        // the files of an older mwpipe: quiet MP3 files of the server
        let samples = (0..12_000).map(|i| (i as f32 / 10.0).sin() * 0.05).collect();
        let quiet = crate::voices::audio::encode_mp3(&crate::voices::audio::Pcm { rate: 24_000, samples }).unwrap();
        let cache = walk_files(&s.cache_dir.join("voices"));
        cache.iter().for_each(|file| fs::write(file, &quiet).unwrap());
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let (result, logs) = capture_logs(|| ws.normalize_voices());
        result.unwrap();
        assert!(logs.iter().any(|(_, line)| line.contains("normalized 2 files")), "{logs:?}");
        let normalized = fs::read(&cache[0]).unwrap();
        assert_ne!(normalized, quiet);
        let placed = walk_files(&s.voices_dir());
        assert_eq!(placed.len(), 2);
        assert!(placed.iter().all(|file| cache.iter().any(|c| fs::read(c).unwrap() == fs::read(file).unwrap())));
        assert!(placed.iter().all(|file| fs::read(file).unwrap() != quiet));
    }

    #[rstest]
    fn import_warns_about_another_voices_toml(dir: TempDir) {
        let a = setup(&dir.path().join("a"));
        touch(&a.cache_dir.join(format!("voices/{}.mp3", "a".repeat(64))), b"ID3");
        touch(&a.state_dir.join("voices.json"), format!("{{\"x.mp3\": \"{}\"}}", "a".repeat(64)).as_bytes());
        let zip = dir.path().join("voices.zip");
        let ws = |s: &Settings| Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws(&a).export_voices(zip.to_str().unwrap())).0.unwrap();
        let b = setup(&dir.path().join("b"));
        touch(&b.config_dir.join("voices.toml"), format!("{CONFIG}model = \"other\"\n").as_bytes());
        let logs = capture_logs(|| ws(&b).import_voices(&mut no_reports(), zip.to_str().unwrap())).1;
        assert!(logs.iter().any(|(_, line)| line.contains("is not the same as")), "{logs:?}");
    }

    #[rstest]
    fn dry_run_makes_nothing(dir: TempDir) {
        let mut s = setup(dir.path());
        s.dry_run = true;
        let tts = FakeTts::default();
        let dry_run = |s: &Settings| {
            let ws = Workspace::new(s.clone(), Options::default()).unwrap();
            let (result, logs) = capture_logs(|| ws.voices_with(&mut no_reports(), &tts, &FakeCloner::default(), true));
            result.unwrap();
            logs
        };
        let logs = dry_run(&s);
        assert!(tts.calls.lock().unwrap().is_empty() && output(&s).is_empty());
        assert!(
            logs.iter().any(|(_, line)| line.ends_with("[dry-run] voices: would make 2 texts (2 files)")),
            "{logs:?}"
        );

        // the files in the cache are not counted
        s.dry_run = false;
        run(&s, &tts).unwrap();
        s.dry_run = true;
        let logs = dry_run(&s);
        assert!(
            logs.iter().any(|(_, line)| line.ends_with("[dry-run] voices: would make 0 texts (0 files)")),
            "{logs:?}"
        );
    }

    #[rstest]
    fn dry_run_estimates_the_time_for_each_source(dir: TempDir) {
        let mut s = setup(dir.path());
        s.dry_run = true;
        let dry_run = |s: &Settings, json: bool| {
            let ((result, out), logs) = capture_logs(|| {
                capture_reports(json, |reports| {
                    let ws = Workspace::new(s.clone(), Options::default()).unwrap();
                    ws.voices_with(reports, &FakeTts::default(), &FakeCloner::default(), true)
                })
            });
            result.unwrap();
            (out, logs.into_iter().map(|(_, line)| line).collect::<Vec<_>>())
        };
        let (out, logs) = dry_run(&s, false);
        assert!(logs.iter().any(|l| l.contains("no estimate of the time")), "{logs:?}");
        assert!(out.contains("Morrowind.esm") && out.contains("Mod.esp"), "{out}");
        // the report lines go only to stdout
        assert!(logs.iter().all(|l| !l.contains("Morrowind.esm") && !l.contains("Mod.esp")), "{logs:?}");

        let model = VoiceConfig::load(&s.config_dir.join("voices.toml")).unwrap().tts.model;
        let rate = Rate {
            model,
            servers: vec!["tts".into()],
            texts: 10,
            seconds_per_text: 3600.0,
            seconds_per_character: 0.0,
        };
        rate.save(&s.state_dir.join("voices-rate.json")).unwrap();
        let (out, logs) = dry_run(&s, false);
        assert!(out.lines().any(|l| l.starts_with("(all sources)") && l.contains("2.0")), "{out}");
        assert!(out.lines().any(|l| l.starts_with("Mod.esp ")), "{out}");
        assert!(logs.iter().any(|l| l == "I voices: estimate of the time for the texts that are not in the cache"));

        let (out, _) = dry_run(&s, true);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["voices"]["estimate"]["hours"], 2.0, "{out}");
        assert_eq!(value["voices"]["estimate"]["texts"], 2, "{out}");
        assert!(value["voices"]["counts"]["sources"].is_array(), "{out}");
    }

    #[rstest]
    #[case::table(false, false)]
    #[case::table_modifications(false, true)]
    #[case::json(true, false)]
    #[case::json_modifications(true, true)]
    fn reports_the_lines_whose_text_a_mod_changed(dir: TempDir, #[case] json: bool, #[case] modifications: bool) {
        let mut s = setup(dir.path());
        s.dry_run = true;
        let ws = Workspace::new(s, Options::default()).unwrap();
        let (result, out) = capture_logs(|| {
            capture_detailed_reports(json, modifications, |reports| {
                ws.voices_with(reports, &FakeTts::default(), &FakeCloner::default(), true)
            })
        })
        .0;
        result.unwrap();
        if json {
            let value: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(value["voices"]["counts"]["lines"]["changed"], 1, "{out}");
            let expected = modifications
                .then(|| serde_json::json!([{"id": "2", "source": "Morrowind.esm", "old": "Bye.", "new": "Goodbye."}]));
            assert_eq!(value["voices"].get("changed"), expected.as_ref(), "{out}");
        } else {
            assert!(out.lines().any(|l| l.starts_with("changed by mods") && l.ends_with(" 1")), "{out}");
            let row = out.lines().find(|l| l.starts_with("2 ")).map(|l| l.split_whitespace().collect::<Vec<_>>());
            assert_eq!(row, modifications.then(|| vec!["2", "Morrowind.esm", "Bye.", "Goodbye."]), "{out}");
        }
    }

    /// Up to mwpipe 1.8, the output directory itself was the data= line.
    #[rstest]
    fn a_run_replaces_the_old_data_line_with_the_sources(dir: TempDir) {
        let s = setup(dir.path());
        let mut cfg = OpenMWConfig::load(&s.openmw_cfg).unwrap();
        cfg.data.push(s.voices_dir());
        cfg.save(&s.openmw_cfg, None).unwrap();
        touch(&s.voices_dir().join("Sound/Vo/AIV/nord/m/9.mp3"), b"old");
        let key = "a".repeat(64);
        touch(&s.state_dir.join("voices.json"), format!("{{\"nord/m/9.mp3\": \"{key}\"}}").as_bytes());
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(voice_data(&s), ["Mod.esp.voices", "Morrowind.esm.voices"]);
        assert!(!s.voices_dir().join("Sound").exists());
    }

    #[rstest]
    #[case::no_vov("", "Voices of Vvardenfell")]
    #[case::no_voice(&format!("{LINES}[tts]\nendpoint = \"http://tts/v1\"\n[voices]\n\"nord/f\" = \"x\"\n"), "nord/m: 2 files")]
    #[case::no_config("-", "needs")]
    #[case::unknown_plugin(&format!("{LINES}plugins = [\"Mod.esp\", \"Md.esp\"]\n[tts]\nendpoint = \"http://tts/v1\"\n[voices]\ndefault = \"n\"\n"), "has md.esp, but")]
    fn stops_before_generation(dir: TempDir, #[case] config: &str, #[case] message: &str) {
        let s = setup(dir.path());
        match config {
            "" => fs::remove_dir_all(s.mods_dir.join("VoV/scripts")).unwrap(),
            "-" => fs::remove_file(s.config_dir.join("voices.toml")).unwrap(),
            text => fs::write(s.config_dir.join("voices.toml"), text).unwrap(),
        }
        let tts = FakeTts::default();
        let err = run(&s, &tts).unwrap_err().to_string();
        assert!(err.contains(message), "{err}");
        assert!(tts.calls.lock().unwrap().is_empty());
    }

    #[rstest]
    fn configure_keeps_the_voices_directory_last(dir: TempDir) {
        let s = setup(dir.path());
        fs::create_dir_all(s.voices_dir().join("Mod.esp.voices")).unwrap();
        fs::create_dir_all(s.voices_dir().join("Morrowind.esm.voices")).unwrap();
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.configure()).0.unwrap();
        let data = OpenMWConfig::load(&s.openmw_cfg).unwrap().data;
        let voices = s.voices_dir();
        assert_eq!(
            data[data.len() - 3..],
            [s.generated_dir.clone(), voices.join("Mod.esp.voices"), voices.join("Morrowind.esm.voices")]
        );
    }

    /// Up to mwpipe 1.11, the directory of a source had the name of the plugin: plox and gocoverify took the
    /// data= line for a plugin. `configure` gives the directory the new name.
    #[rstest]
    fn configure_renames_the_directories_of_the_sources(dir: TempDir) {
        let s = setup(dir.path());
        touch(&s.voices_dir().join("Morrowind.esm/Sound/Vo/AIV/nord/m/2.mp3"), b"a");
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.configure()).0.unwrap();
        assert!(!s.voices_dir().join("Morrowind.esm").exists());
        assert!(s.voices_dir().join("Morrowind.esm.voices/Sound/Vo/AIV/nord/m/2.mp3").is_file());
        assert_eq!(voice_data(&s), ["Morrowind.esm.voices"]);
    }

    /// The setup of `setup`, with voiced lines in the game: three clips of the nord men, and three clips of the
    /// unique character "a" (a Say in its script). Each clip is one second.
    fn setup_cloning(dir: &Path, voices: &str) -> Settings {
        let s = setup(dir);
        // a [lines] table of the test gets the settings of LINES too
        let voices = if voices.contains("[lines]\n") {
            voices.replace("[lines]\n", LINES)
        } else {
            format!("{voices}\n{LINES}")
        };
        let config = format!("[tts]\nendpoint = \"http://tts/v1\"\n[cloning]\nreference_seconds = 3\n{voices}\n");
        touch(&s.config_dir.join("voices.toml"), config.as_bytes());
        let mut records = vec![
            dial("t", 0),
            info("1", "Hello.", -1, &[(b"RNAM", "Nord")]),
            info("2", "Bye.", -1, &[(b"RNAM", "Nord")]),
            npc("a", "Nord", false, "", ""),
            crate::testutil::record(
                b"NPC_",
                &[
                    (b"NAME", b"a\0"),
                    (b"FNAM", b"a\0"),
                    (b"RNAM", b"Nord\0"),
                    (b"SCRI", b"a_script\0"),
                    (b"FLAG", &[0; 4]),
                ],
            ),
            npc("b", "Nord", false, "", ""),
            cell("Balmora", None, "", &["a", "b"]),
            dial("Hello", 1),
        ];
        let mut say = String::from("begin a_script\n");
        for i in 0..3 {
            let sound = format!("Vo\\n\\m\\Hlo_{i}.mp3");
            records.push(info(
                &format!("v{i}"),
                "Well met, my friend.",
                0,
                &[(b"RNAM", "Nord"), (b"SNAM", sound.as_str())],
            ));
            touch(&s.morrowind_data.join(format!("Sound/Vo/n/m/Hlo_{i}.mp3")), TONE);
            say.push_str(&format!("Say \"Vo\\a\\{i}.mp3\" \"I am the one and only.\"\n"));
            touch(&s.morrowind_data.join(format!("Sound/Vo/a/{i}.mp3")), TONE);
        }
        records.push(crate::voices::records::tests::script("a_script", &format!("{say}end")));
        plugin(&s.morrowind_data.join("Morrowind.esm"), &records);
        s
    }

    #[rstest]
    fn original_voices_are_cloned_and_unique_characters_get_their_own(dir: TempDir) {
        let s = setup_cloning(dir.path(), "[voices]\ndefault = \"original\"");
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        run_with(&s, &tts, &cloner, true).unwrap();
        let mut voices: Vec<(String, String)> = tts.calls.lock().unwrap().clone();
        voices.sort();
        // line 2 has a VoV file for nord/m: the step replaces only that file
        let expected = [("clone-a", "New line."), ("clone-nord-m", "Goodbye."), ("clone-nord-m", "New line.")];
        assert_eq!(voices, expected.map(|(a, b)| (a.to_string(), b.to_string())));
        let mut references = cloner.references.lock().unwrap().clone();
        references.sort();
        assert_eq!(references, ["a", "nord/m"]);
        let files: Vec<String> = output(&s).into_iter().map(|(path, _)| path).collect();
        assert_eq!(files, ["nord/m/2.mp3", "nord/m/3.mp3", "nord/m/a/3.mp3"]);

        // the second run uses the cache: no references, no lines
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        run_with(&s, &tts, &cloner, false).unwrap();
        assert!(tts.calls.lock().unwrap().is_empty() && cloner.references.lock().unwrap().is_empty());
    }

    #[rstest]
    fn hand_picked_references_use_the_files_in_the_given_order(dir: TempDir) {
        // the Say lines of "a" for the voice of the nord men; the files in the forms of the game and of mwpipe
        let picked = "[cloning.references]\n\"Nord/m\" = ['Vo\\a\\2.mp3', 'Sound/Vo/a/0.mp3', 'vo/a/1.mp3']";
        let s = setup_cloning(dir.path(), &format!("[voices]\ndefault = \"original\"\n{picked}"));
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        capture_logs(|| run_with(&s, &tts, &cloner, true)).0.unwrap();
        let texts = cloner.texts.lock().unwrap().clone();
        assert_eq!(texts["nord/m"], ["I am the one and only."; 3].join(" "));
    }

    #[rstest]
    #[case::unknown_file("\"nord/m\" = ['Vo/n/m/Hlo_0.mp3', 'Vo/n/m/none.mp3']", "  vo/n/m/none.mp3")]
    #[case::not_an_actor("nobody = ['Vo/a/0.mp3']", "\"nobody\" in [cloning.references] is not a race and sex")]
    #[case::too_short("\"nord/m\" = ['Vo/a/0.mp3']", "give less than 3 s of usable audio")]
    fn hand_picked_references_stop_the_step_on_errors(dir: TempDir, #[case] entry: &str, #[case] message: &str) {
        let config = format!("[voices]\ndefault = \"original\"\n[cloning.references]\n{entry}");
        let s = setup_cloning(dir.path(), &config);
        let tts = FakeTts::default();
        let err = run_with(&s, &tts, &FakeCloner::default(), true).unwrap_err().to_string();
        assert!(err.contains(message), "{err}");
        assert!(tts.calls.lock().unwrap().is_empty());
    }

    /// The setup of `setup_cloning`, with `files` in the folder `designed_dir` and more `voices` settings.
    fn setup_designed(dir: &Path, files: &[(&str, &[u8])], voices: &str) -> Settings {
        let designed = dir.join("designed");
        fs::create_dir_all(&designed).unwrap();
        for (name, data) in files {
            touch(&designed.join(name), data);
        }
        let config = format!("designed_dir = '{}'\n[voices]\ndefault = \"original\"\n{voices}", designed.display());
        setup_cloning(dir, &config)
    }

    #[rstest]
    fn a_designed_voice_replaces_the_clips_of_the_game(dir: TempDir) {
        let wav = crate::voices::cloning::tests::designed_wav(4.0);
        let files: [(&str, &[u8]); 3] =
            [("nord-m.wav", &wav), ("nord-m.txt", b"A voice that I made.\n"), ("notes.md", b"not a voice")];
        let s = setup_designed(dir.path(), &files, "");
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        run_with(&s, &tts, &cloner, true).unwrap();
        assert_eq!(cloner.texts.lock().unwrap()["nord/m"], "A voice that I made.");
    }

    #[rstest]
    #[case::unknown_name("dwemer-x.wav", "", "the file name is not a race and sex or the ID")]
    #[case::no_transcript("nord-m.wav", "", "nord-m.txt is missing")]
    #[case::hand_picked("nord-m.wav", "[cloning.references]\n\"nord/m\" = ['Vo/a/0.mp3']", "Remove one of them")]
    fn designed_voices_stop_the_step_on_errors(
        dir: TempDir,
        #[case] file: &str,
        #[case] voices: &str,
        #[case] message: &str,
    ) {
        let wav = crate::voices::cloning::tests::designed_wav(4.0);
        let transcript: &[u8] = if voices.is_empty() { b"" } else { b"Some words." };
        let files: Vec<(&str, &[u8])> =
            if voices.is_empty() { vec![(file, &wav)] } else { vec![(file, &wav), ("nord-m.txt", transcript)] };
        let s = setup_designed(dir.path(), &files, voices);
        let tts = FakeTts::default();
        let err = run_with(&s, &tts, &FakeCloner::default(), true).unwrap_err().to_string();
        assert!(err.contains(message), "{err}");
        assert!(tts.calls.lock().unwrap().is_empty());
    }

    #[rstest]
    fn a_limit_gives_profiles_only_for_the_selected_lines(dir: TempDir) {
        let s = setup_cloning(dir.path(), "[voices]\ndefault = \"original\"\n[lines]\nlimit = 1");
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        run_with(&s, &tts, &cloner, true).unwrap();
        assert_eq!((tts.calls.lock().unwrap().len(), cloner.references.lock().unwrap().len()), (1, 1));
        assert_eq!(output(&s).len(), 1);

        // the next runs continue from the cache
        for _ in 0..3 {
            run_with(&s, &FakeTts::default(), &FakeCloner::default(), true).unwrap();
        }
        assert_eq!(output(&s).len(), 3);
    }

    #[rstest]
    #[case::one_group("", &[&["a", "nord/m"][..]], 3)]
    #[case::no_limit("max_profiles = 0", &[&["a", "nord/m"][..]], 3)]
    #[case::two_groups("max_profiles = 1", &[&["a"][..], &["nord/m"]], 3)]
    #[case::limit_for_all_groups("max_profiles = 1\n[lines]\nlimit = 1", &[&["nord/m"][..]], 1)]
    fn max_profiles_makes_the_lines_in_groups(
        dir: TempDir,
        #[case] config: &str,
        #[case] groups: &[&[&str]],
        #[case] calls: usize,
    ) {
        let s = setup_cloning(dir.path(), &format!("{config}\n[voices]\ndefault = \"original\""));
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        run_with(&s, &tts, &cloner, true).unwrap();
        assert_eq!(*cloner.groups.lock().unwrap(), groups);
        assert_eq!(tts.calls.lock().unwrap().len(), calls);
    }

    #[rstest]
    fn cloning_needs_the_consent(dir: TempDir) {
        let s = setup_cloning(dir.path(), "[voices]\ndefault = \"original\"");
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        let err = run_with(&s, &tts, &cloner, false).unwrap_err().to_string();
        assert!(err.contains("VOICE_CLONING_CONSENT=yes"), "{err}");
        assert!(tts.calls.lock().unwrap().is_empty() && cloner.references.lock().unwrap().is_empty());
    }

    const SHORT: &str = "[cloning]\nreference_seconds = 10\nunique_min_seconds = 5\n";

    #[rstest]
    #[case::named_voices("[cloning]\nunique_actors = false\n", "[voices]\ndefault = \"n\"", &["n"])]
    #[case::unique_only("", "[voices]\ndefault = \"n\"", &["clone-a", "n"])]
    #[case::actor_named("", "[voices]\ndefault = \"original\"\n[actors]\na = \"hero\"", &["clone-nord-m", "hero"])]
    // the clips of "a" have 3.5 s
    #[case::short_unique(SHORT, "[voices]\ndefault = \"original\"", &["clone-nord-m"])]
    #[case::short_but_set(SHORT, "[voices]\ndefault = \"original\"\n[actors]\na = \"original\"", &["clone-a", "clone-nord-m"])]
    fn the_settings_select_the_voices(
        dir: TempDir,
        #[case] cloning: &str,
        #[case] voices: &str,
        #[case] expected: &[&str],
    ) {
        let s = setup_cloning(dir.path(), voices);
        if !cloning.is_empty() {
            let config = format!("[tts]\nendpoint = \"http://tts/v1\"\n{cloning}{voices}\n{LINES}");
            touch(&s.config_dir.join("voices.toml"), config.as_bytes());
        }
        let tts = FakeTts::default();
        run_with(&s, &tts, &FakeCloner::default(), true).unwrap();
        let mut voices: Vec<String> = tts.calls.lock().unwrap().iter().map(|(v, _)| v.clone()).collect();
        voices.sort();
        voices.dedup();
        assert_eq!(voices, expected);
    }

    #[rstest]
    fn a_race_without_voice_files_is_reported(dir: TempDir) {
        let s = setup_cloning(dir.path(), "[voices]\ndefault = \"original\"");
        for i in 0..3 {
            fs::remove_file(s.morrowind_data.join(format!("Sound/Vo/n/m/Hlo_{i}.mp3"))).unwrap();
        }
        let err = run(&s, &FakeTts::default()).unwrap_err().to_string();
        assert!(err.contains("nord/m (original)"), "{err}");
    }

    #[rstest]
    fn a_skipped_race_needs_no_voice_files(dir: TempDir) {
        let s = setup_cloning(dir.path(), "[voices]\ndefault = \"original\"\nnord = \"skip\"");
        for i in 0..3 {
            fs::remove_file(s.morrowind_data.join(format!("Sound/Vo/n/m/Hlo_{i}.mp3"))).unwrap();
        }
        let tts = FakeTts::default();
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let (result, logs) = capture_logs(|| ws.voices_with(&mut no_reports(), &tts, &FakeCloner::default(), true));
        result.unwrap();
        // only the character "a" keeps its files: it has a voice of its own (unique_actors)
        let paths: Vec<String> = output(&s).into_iter().map(|(path, _)| path).collect();
        assert!(!paths.is_empty() && paths.iter().all(|p| p.starts_with("nord/m/a/")), "{paths:?}");
        assert!(logs.iter().any(|(_, line)| line.contains("files skipped, because voices.toml")), "{logs:?}");
    }

    #[rstest]
    #[case::all_placed(3, &[], false, None)]
    #[case::failed_texts(1, &["a"], false, Some("voices: 2 files have no audio, because 1 texts failed."))]
    #[case::import_without_audio(1, &[], true, Some("voices: 2 files have no audio in the cache."))]
    #[case::import_with_all_audio(3, &[], true, None)]
    fn the_result_warns_about_files_without_audio(
        #[case] placed: usize,
        #[case] failed: &[&str],
        #[case] offline: bool,
        #[case] expected: Option<&str>,
    ) {
        let failed: Vec<String> = failed.iter().map(|f| f.to_string()).collect();
        let ((), logs) = capture_logs(|| report_result(3, placed, &failed, offline));
        let warning = logs.iter().find(|(level, _)| *level == log::Level::Warn).map(|(_, text)| text.as_str());
        match expected {
            Some(text) => assert!(warning.is_some_and(|w| w.contains(text)), "{warning:?}"),
            None => assert_eq!(warning, None),
        }
    }
}
