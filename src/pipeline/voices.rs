//! The voices step: generate Voices of Vvardenfell files for the lines that have none (see `crate::voices`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::bail;
use crate::openmw_cfg::OpenMWConfig;
use crate::settings::read_tts_keys;
use crate::util::{Align, Reports, Result, Table, check_writable, ext_lower};
use crate::voices::cache::Job;
use crate::voices::cloning::{self, CONSENT_VAR, Cloner, HttpCloner};
use crate::voices::config::{ORIGINAL, SKIP, VoiceConfig};
use crate::voices::estimate::Rate;
use crate::voices::filter::Filter;
use crate::voices::output::{apply, output_dirs};
use crate::voices::records::{LoadOrder, read_load_order};
use crate::voices::tts::{HttpTts, Keys, Tts};
use crate::voices::{self, CREATURE, PlanJobs, VOV_CONTENT, VOV_SCRIPT};

use super::Workspace;
use super::plugins::{archive_files, plugins_by_name};

mod commands;
mod forget;
mod generation;
mod preview;
mod references;

pub use forget::ForgetOptions;
use generation::{Inputs, Services};
use references::{References, references};

/// The files of the voices step in the state directory: the LocalAI voice profiles, the manifest of the voice
/// files, and the measured rate of the TTS service.
const PROFILES: &str = "voice-profiles.json";
const MANIFEST: &str = "voices.json";
const RATE: &str = "voices-rate.json";

/// Why a filter that selects files can have no file to make.
const NO_FILES: &str = "voices.toml gives no voice for these lines ('skip', or no voice for the creature), 'skip_macros' \
     skips their texts, or the texts have no words (for example only a stage direction in brackets).";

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

    /// voices.toml and the keys of its TTS servers.
    fn voice_settings(&self) -> Result<(VoiceConfig, Keys)> {
        let vcfg = VoiceConfig::load(&self.settings.voices_config())?;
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
        self.make_voices(reports, Some(Services { tts, cloner, consent }), &self.options.voices_filter)
    }

    /// The voices step. `services: None`: make no new files, use only the files in the cache. The step makes and places
    /// only the files of `filter`, and does not change the other files.
    fn make_voices(&self, reports: &mut Reports, services: Option<Services>, filter: &Filter) -> Result<()> {
        let cfg = self.load_cfg()?;
        let out_dir = self.settings.voices_dir();
        let data_dirs = self.game_dirs(&cfg)?;
        let inputs = self.voice_jobs(reports, &cfg, &data_dirs, filter)?;
        let rate_file = self.settings.state_dir.join(RATE);
        if self.settings.dry_run {
            if services.is_some() {
                let selection = inputs.selection();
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
                let result = inputs.generate(services)?;
                let rate = match result.rate {
                    Some(rate) => {
                        rate.save(&rate_file)?;
                        Some(rate)
                    }
                    None => Rate::load(&rate_file)?,
                };
                inputs.estimate(reports, rate.as_ref());
                result.failed
            }
            None => Vec::new(),
        };
        let manifest = self.settings.state_dir.join(MANIFEST);
        let result = apply(&inputs.jobs, &inputs.cache, &out_dir, &manifest, !filter.is_empty())?;
        log::info!("voices: {} files in {}, {} old files removed", result.placed, out_dir.display(), result.removed);
        if !filter.is_empty() {
            log::info!("voices: {} files outside the filters stay as they are", result.others);
        }
        if result.kept > 0 {
            log::info!(
                "voices: {} files keep the audio that 'voices forget' removed from the cache, because there is no new \
                 audio",
                result.kept
            );
        }
        report_result(inputs.jobs.len(), result.placed, &failed, services.is_none());
        self.save_voice_data(cfg, data_dirs)
    }

    /// Set the data directories in openmw.cfg: `data_dirs`, then one for each source with voice files (the highest
    /// priority).
    fn save_voice_data(&self, mut cfg: OpenMWConfig, data_dirs: Vec<PathBuf>) -> Result<()> {
        let data: Vec<PathBuf> = data_dirs.into_iter().chain(output_dirs(&self.settings.voices_dir())).collect();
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

    /// Read the plugins of the load order and the references, and calculate the files to make for `filter`. Stop if
    /// voices.toml gives no voice for some files.
    fn voice_jobs(
        &self,
        reports: &mut Reports,
        cfg: &OpenMWConfig,
        data_dirs: &[PathBuf],
        filter: &Filter,
    ) -> Result<Inputs> {
        let mut scan = self.scan_voices(cfg, data_dirs)?;
        filter.apply(&mut scan.plan, &scan.order)?;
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
        // with a filter, the speaker can have files outside the filter
        if filter.is_empty() && !unused.is_empty() {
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
        let mut vcfg = VoiceConfig::load(&self.settings.voices_config())?;
        if let Some(limit) = self.options.voices_limit {
            vcfg.lines.limit = limit;
        }
        self.scan_with(cfg, data_dirs, vcfg)
    }

    /// `scan_voices` with the settings `vcfg`.
    fn scan_with(&self, cfg: &OpenMWConfig, data_dirs: &[PathBuf], mut vcfg: VoiceConfig) -> Result<Scan> {
        let available = plugins_by_name(data_dirs);
        let plugins: Vec<PathBuf> = cfg
            .content
            .iter()
            .filter_map(|c| available.get(&c.to_lowercase()))
            .filter(|p| has_lines(p))
            .cloned()
            .collect();
        let archives = archive_files(&cfg.archives, data_dirs);

        log::info!("voices: reading {} plugins", plugins.len());
        let order = read_load_order(&plugins)?;
        check_plugins(&order, &vcfg)?;
        report_actors(&order);
        let references = references(&order, &mut vcfg, data_dirs, &archives)?;
        let cloned = references.cloned_voices();
        let base =
            if vcfg.lines.regenerate_changed { voices::base_texts(&available, &cfg.content)? } else { HashMap::new() };
        let index = voices::voice_index(data_dirs, &archives);
        let plan = voices::plan(&order, &index, &vcfg, &base);
        Ok(Scan { vcfg, references, cloned, order, index, base, plan })
    }

    /// The jobs of a scan, with the settings and the references that make them.
    fn inputs(&self, scan: Scan, jobs: IndexMap<voices::Dir, Job>) -> Inputs {
        Inputs { vcfg: scan.vcfg, references: scan.references.clips, jobs, cache: self.settings.voices_cache() }
    }
}

/// The load order, the settings with the voices of the references, and the plan of the files.
struct Scan {
    vcfg: VoiceConfig,
    references: References,
    /// The voices of the references.
    cloned: voices::ClonedVoices,
    order: LoadOrder,
    /// The voice files that the user has.
    index: voices::VoiceIndex,
    /// The texts of the base game (empty without `regenerate_changed`).
    base: HashMap<String, String>,
    plan: voices::Plan,
}

/// Return true if a plugin can have dialogue lines, from its extension.
fn has_lines(plugin: &Path) -> bool {
    matches!(ext_lower(plugin).as_str(), "esm" | "esp" | "omwaddon" | "omwgame")
}

impl Scan {
    /// The jobs of the plan, and the text macros that have no value. Stop if voices.toml gives no voice for some
    /// files.
    fn jobs(&self, reports: &mut Reports) -> Result<(IndexMap<voices::Dir, Job>, voices::RemovedMacros)> {
        let PlanJobs { jobs, mut missing, skipped, removed } =
            voices::make_jobs(&self.plan, &self.order, &self.vcfg, &self.cloned);
        report_skipped(reports, &skipped);
        if let Some(creature) = missing.remove(CREATURE) {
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
            "voices: {} files have no new audio, because {} texts failed. Run the step again to try them again.",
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
    use crate::testutil::{dir, make_zip, settings, touch};
    use crate::util::{capture_logs, walk_files};
    use crate::voices::audio::tests::TONE;
    use crate::voices::cloning::tests::FakeCloner;
    use crate::voices::filter::tests::filter;
    use crate::voices::records::tests::{cell, dial, info, npc, plugin, script};
    use crate::voices::tts::tests::FakeTts;
    use rstest::rstest;
    use std::fs;
    use tempfile::TempDir;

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
    pub(super) fn voice_data(s: &Settings) -> Vec<String> {
        let data = OpenMWConfig::load(&s.openmw_cfg).unwrap().data;
        data.iter().filter_map(|d| d.strip_prefix(s.voices_dir()).ok()).map(|d| d.display().to_string()).collect()
    }

    /// VoV does not look for files in `nord` or directly in `AIV`: this file does not change the plan, also if
    /// a mod changed its line.
    #[rstest]
    fn a_file_in_an_unknown_directory_gives_a_warning(dir: TempDir, #[values("nord/2", "2")] file: &str) {
        let s = setup(dir.path());
        touch(&s.mods_dir.join(format!("VoV/Sound/Vo/AIV/{file}.mp3")), b"");
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let (result, logs) =
            capture_logs(|| ws.voices_with(&mut no_reports(), &FakeTts::default(), &FakeCloner::default(), true));
        result.unwrap();
        let warning = format!("cannot find 1 files (for example sound/vo/aiv/{file}.mp3)");
        assert!(logs.iter().any(|(level, m)| *level == log::Level::Warn && m.contains(&warning)), "{logs:?}");
        assert_eq!(
            output(&s).iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>(),
            ["nord/m/2.mp3", "nord/m/3.mp3"]
        );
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
        let archive = make_zip(&s.downloads_dir.join("Mod.zip"), &[("Mod.esp", &esp)]);
        crate::testutil::write_collection(
            &s,
            &serde_json::json!({
                "info": {"name": "Test"},
                "mods": [{"name": "Mod", "source": {"type": "nexus", "modId": 1, "fileId": 2,
                                                    "md5": crate::util::md5sum(&archive).unwrap()}}],
            }),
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

    #[rstest]
    fn plugins_make_only_the_lines_of_their_sources(dir: TempDir) {
        let s = setup(dir.path());
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("[tts]", "plugins = [\"mod.ESP\"]\n[tts]")).unwrap();
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(output(&s), [("nord/m/3.mp3".to_string(), "New line.".to_string())]);
        assert_eq!(voice_data(&s), ["Mod.esp.voices"]);
    }

    /// Run the step with a filter. Return the log.
    fn run_filter(s: &Settings, tts: &FakeTts, flags: &[(&str, &str)]) -> Vec<String> {
        let options = Options { voices_filter: filter(flags), ..Options::default() };
        let ws = Workspace::new(s.clone(), options).unwrap();
        let (result, logs) = capture_logs(|| ws.voices_with(&mut no_reports(), tts, &FakeCloner::default(), true));
        result.unwrap();
        logs.into_iter().map(|(_, line)| line).collect()
    }

    #[rstest]
    fn a_filter_makes_its_files_and_keeps_the_others(dir: TempDir) {
        let mut s = setup(dir.path());
        let tts = FakeTts::default();
        run_filter(&s, &tts, &[("--plugin", "mod.esp")]);
        assert_eq!(output(&s), [("nord/m/3.mp3".to_string(), "New line.".to_string())]);

        // a different voice changes the keys of all files: the file outside the filter stays with its old audio
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("\"n\"", "\"other\"")).unwrap();
        run_filter(&s, &tts, &[("--line", "2")]);
        let calls: Vec<String> = tts.calls.lock().unwrap().iter().map(|(v, t)| format!("{v}: {t}")).collect();
        assert_eq!(calls, ["n: New line.", "other: Goodbye."]);
        assert_eq!(output(&s).len(), 2);
        assert_eq!(voice_data(&s), ["Mod.esp.voices", "Morrowind.esm.voices"]);

        // the dry run counts only the files of the filter
        s.dry_run = true;
        let logs = run_filter(&s, &tts, &[("--line", "3")]);
        assert!(logs.iter().any(|l| l.ends_with("would make 1 texts (1 files)")), "{logs:?}");
    }

    /// The limit applies after the filter: line 3 is not a part of the sample.
    #[rstest]
    fn the_limit_applies_to_the_files_of_the_filter(dir: TempDir) {
        let s = setup(dir.path());
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("[tts]", "limit = 1\n[tts]")).unwrap();
        for line in ["2", "3"] {
            run_filter(&s, &FakeTts::default(), &[("--line", line)]);
        }
        assert_eq!(output(&s).len(), 2);
    }

    /// `--limit` overrides `limit` in `[lines]`. The plan has 2 texts.
    #[rstest]
    #[case::only_the_setting("limit = 1\n", None, 1)]
    #[case::only_the_flag("", Some(1), 1)]
    #[case::a_larger_flag("limit = 1\n", Some(2), 2)]
    #[case::a_smaller_flag("limit = 2\n", Some(1), 1)]
    #[case::no_limit("limit = 1\n", Some(0), 2)]
    fn the_flag_overrides_the_limit(
        dir: TempDir,
        #[case] setting: &str,
        #[case] flag: Option<usize>,
        #[case] expected: usize,
    ) {
        let s = setup(dir.path());
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("[tts]", &format!("{setting}[tts]"))).unwrap();
        let ws = Workspace::new(s.clone(), Options { voices_limit: flag, ..Options::default() }).unwrap();
        ws.voices_with(&mut no_reports(), &FakeTts::default(), &FakeCloner::default(), true).unwrap();
        assert_eq!(output(&s).len(), expected);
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

    /// A script plays the voice of a creature from the player, and names a WAV file (Dagoth Ur). The automatic clips do
    /// not have the line, but the user can select it.
    #[rstest]
    #[case::not_picked("", None)]
    #[case::picked("\n[cloning.references]\ndagoth = ['Vo/a/God.mp3']", Some("I am a god, my friend."))]
    fn a_creature_gets_the_picked_lines_of_the_player(
        dir: TempDir,
        #[case] picked: &str,
        #[case] expected: Option<&str>,
    ) {
        let s = setup_cloning(dir.path(), &format!("[voices]\ndefault = \"original\"{picked}"));
        touch(&s.morrowind_data.join("Sound/Vo/a/God.mp3"), &TONE.repeat(4));
        let records = [
            crate::testutil::record(b"CREA", &[(b"NAME", b"dagoth\0")]),
            script("Welcome", "begin Welcome\nPlayer->Say, \"Vo\\a\\God.wav\", \"I am a god, my friend.\"\nend"),
            cell("Red Mountain", None, "", &["dagoth"]),
            dial("t", 0),
            info("g", "Come to me.", -1, &[(b"ONAM", "dagoth")]),
        ];
        plugin(&s.mods_dir.join("Mod/Mod.esp"), &records);
        let (tts, cloner) = (FakeTts::default(), FakeCloner::default());
        capture_logs(|| run_with(&s, &tts, &cloner, true)).0.unwrap();
        assert_eq!(cloner.texts.lock().unwrap().get("dagoth").map(String::as_str), expected);
        let made = tts.calls.lock().unwrap().iter().any(|(_, text)| text == "Come to me.");
        assert_eq!(made, expected.is_some());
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
    #[case::failed_texts(1, &["a"], false, Some("voices: 2 files have no new audio, because 1 texts failed."))]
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
