//! The voices step: generate Voices of Vvardenfell files for the lines that have none (see `crate::voices`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::bail;
use crate::settings::read_tts_keys;
use crate::util::{Context, Result, ext_lower, file_name, sorted_dir};
use crate::voices::cloning::{self, CONSENT_VAR, Clip, Cloner, HttpCloner, Reference, Sounds};
use crate::voices::config::{ORIGINAL, REFERENCE_SECONDS, Server, VoiceConfig};
use crate::voices::generate::{Backend, HttpTts, Speakers, Tts, apply, needs_generation, run_jobs};
use crate::voices::records::{LoadOrder, read_load_order};
use crate::voices::transfer::{self, STDIO};
use crate::voices::{self, VOV_CONTENT, VOV_SCRIPT};

use super::Workspace;
use super::plugins::plugins_by_name;

impl Workspace {
    pub fn voices(&self) -> Result<()> {
        let vcfg = VoiceConfig::load(&self.settings.config_dir.join("voices.toml"))?;
        let names: Vec<String> = vcfg.tts.servers.iter().map(|s| s.name.clone()).collect();
        let keys = read_tts_keys()?.for_servers(&names);
        let cloner = HttpCloner::new(keys.clone(), self.settings.state_dir.join("voice-profiles.json"));
        let consent = cloning::consent_given(std::env::var(CONSENT_VAR).ok().as_deref());
        self.voices_with(&HttpTts::new(keys), &cloner, consent)
    }

    /// `consent`: the user allows mwpipe to give clips of the game voices to the TTS service, to clone them.
    pub(super) fn voices_with(&self, tts: &dyn Tts, cloner: &dyn Cloner, consent: bool) -> Result<()> {
        self.make_voices(Some(Services { tts, cloner, consent }))
    }

    /// Write the generated voices to a ZIP file (`-`: stdout), for `voices import` on another computer.
    pub fn export_voices(&self, dest: &str) -> Result<()> {
        let (manifest, cache) = (self.settings.state_dir.join("voices.json"), self.settings.cache_dir.join("voices"));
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
    pub fn import_voices(&self, source: &str) -> Result<()> {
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
        self.make_voices(None)
    }

    /// The voices step. `services: None`: make no new files, use only the files in the cache.
    fn make_voices(&self, services: Option<Services>) -> Result<()> {
        let mut cfg = self.load_cfg()?;
        let out_dir = self.settings.voices_dir();
        let data_dirs: Vec<PathBuf> = cfg.data.iter().filter(|d| **d != out_dir).cloned().collect();
        if voices::find_vov(&data_dirs).is_none() {
            bail!(
                "The voices step needs Kezyma's Voices of Vvardenfell, but no data= directory has {VOV_SCRIPT}. \
                 Add VoV to the collection, or do not run the voices step."
            );
        }
        if !cfg.content.iter().any(|c| c.eq_ignore_ascii_case(VOV_CONTENT)) {
            log::warn!("voices: {VOV_CONTENT} is not in content=, thus OpenMW does not run VoV");
        }
        let mut vcfg = VoiceConfig::load(&self.settings.config_dir.join("voices.toml"))?;
        let available = plugins_by_name(&data_dirs);
        let plugins: Vec<PathBuf> = cfg
            .content
            .iter()
            .filter_map(|c| available.get(&c.to_lowercase()))
            .filter(|p| matches!(ext_lower(p).as_str(), ".esm" | ".esp" | ".omwaddon" | ".omwgame"))
            .cloned()
            .collect();
        let archives = archives(&cfg.archives, &data_dirs);

        log::info!("voices: reading {} plugins", plugins.len());
        let order = read_load_order(&plugins)?;
        report_actors(&order);
        let (references, copies) = references(&order, &mut vcfg, &data_dirs, &archives)?;
        let hashes = reference_hashes(&references, &copies);
        let base =
            if vcfg.lines.regenerate_changed { voices::base_texts(&available, &cfg.content)? } else { HashMap::new() };
        let plan = voices::plan(&order, &voices::voice_index(&data_dirs, &archives), &vcfg, &base);
        let (jobs, mut missing, removed) = voices::make_jobs(&plan, &order, &vcfg, &hashes);
        if let Some(creature) = missing.remove("creature") {
            log::info!(
                "voices: {} creature lines skipped (set 'creature' in [voices], or the creature in [actors])",
                creature.len()
            );
        }
        check_missing(&missing)?;
        voices::report(&plan, &jobs);
        voices::report_macros(&removed);
        if self.settings.dry_run {
            log::info!("[dry-run] voices: no files generated");
            return Ok(());
        }
        let cache = self.settings.cache_dir.join("voices");
        let failed = match services {
            Some(Services { tts, cloner, consent }) => {
                let servers = if needs_generation(&jobs, &cache) { live_servers(tts, &vcfg)? } else { Vec::new() };
                let mut backends = Vec::new();
                for server in servers {
                    let speakers = speakers(&jobs, &cache, &references, &vcfg, cloner, consent, &server)?;
                    backends.push(Backend { server, speakers });
                }
                run_jobs(&jobs, &vcfg, &cache, tts, &backends)?
            }
            None => Vec::new(),
        };
        let (placed, removed) = apply(&jobs, &cache, &out_dir, &self.settings.state_dir.join("voices.json"))?;
        log::info!("voices: {placed} files in {}, {removed} old files removed", out_dir.display());
        if !failed.is_empty() {
            // one text can be the audio of many files: count the files, not the texts
            log::warn!(
                "voices: {} files have no audio, because {} texts failed. Run the step again to try them again.",
                jobs.len() - placed,
                failed.len()
            );
        } else if services.is_none() && placed < jobs.len() {
            log::warn!(
                "voices: {} files have no audio in the cache. Export the voices again on the computer that made \
                 them, after it ran the voices step for this collection and voices.toml.",
                jobs.len() - placed
            );
        }
        if !cfg.data.contains(&out_dir) {
            cfg.data.push(out_dir); // the highest priority
            self.save_cfg(&cfg)?;
        }
        Ok(())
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

/// The hash of the clip of each reference name. A copy of a character uses the reference of the first ID.
fn reference_hashes(
    references: &BTreeMap<String, Reference>,
    copies: &BTreeMap<String, String>,
) -> voices::ReferenceHashes {
    let mut hashes: voices::ReferenceHashes =
        references.iter().map(|(n, r)| (n.clone(), (n.clone(), r.hash.clone()))).collect();
    for (copy, first) in copies {
        if let Some(reference) = references.get(first) {
            hashes.insert(copy.clone(), (first.clone(), reference.hash.clone()));
        }
    }
    hashes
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
         '{ORIGINAL}' needs voice files of the game for that race and sex or character:\n{}",
        lines.join("\n")
    );
}

/// The reference clips for the voice `original`, by reference name, and the copies of characters (each other ID
/// with the first ID, see `cloning::merge_copies`). With `unique_actors`, each character with a reference of its
/// own gets the voice `original` in `[actors]` (if voices.toml does not set it). A reference in
/// `[cloning.references]` uses the hand-picked files.
fn references(
    order: &LoadOrder,
    vcfg: &mut VoiceConfig,
    data_dirs: &[PathBuf],
    archives: &[PathBuf],
) -> Result<(BTreeMap<String, Reference>, BTreeMap<String, String>)> {
    let mut found = BTreeMap::new();
    if !vcfg.uses_cloning() {
        return Ok((found, BTreeMap::new()));
    }
    let groups = vcfg.voices.values().any(|v| v == ORIGINAL);
    let sounds = Sounds::new(data_dirs, archives);
    let all = cloning::find_clips(order);
    let mut clips = all.clone();
    clips.retain(|name, _| name.contains('/') || order.in_world(name));
    let copies = cloning::merge_copies(order, &mut clips);
    if !copies.is_empty() {
        log::info!("voices: {} actor IDs are copies of other characters and share their voices", copies.len());
        for (copy, first) in &copies {
            log::debug!("voices: {copy} has the voice of {first}");
        }
    }
    let picked = picked_clips(order, vcfg, &all, &copies)?;
    for name in picked.keys() {
        clips.entry(name.clone()).or_default();
    }
    let original = |name: &str| vcfg.actors.get(name).is_some_and(|v| v == ORIGINAL);
    let min_unique = vcfg.cloning.unique_min_seconds.min(vcfg.cloning.reference_seconds);
    let mut short = 0;
    for (name, clips) in clips {
        let is_group = name.contains('/');
        // a character that voices.toml sets to "original"; the others come from unique_actors
        let hand = picked.get(&name);
        let explicit = !is_group
            && (hand.is_some()
                || original(&name)
                || copies.iter().any(|(copy, first)| *first == name && original(copy)));
        let wanted = if is_group { groups } else { vcfg.cloning.unique_actors || explicit };
        if !wanted {
            continue;
        }
        let (list, seconds) = match hand {
            Some(list) => (list, *REFERENCE_SECONDS.end()),
            None => (&clips, vcfg.cloning.reference_seconds),
        };
        match cloning::build(&name, list, &sounds, seconds) {
            Some(reference) if hand.is_some() => {
                let texts: Vec<&str> = list.iter().map(|c| c.text.as_str()).collect();
                if reference.text != texts.join(" ") {
                    log::warn!(
                        "voices: reference {name}: mwpipe cannot use some hand-picked files (missing, cannot be \
                         decoded, shorter than 0.8 s, or more than 60 s in total). Run with --verbose for the details."
                    );
                }
                log::info!("voices: reference {name}: {:.1} s of hand-picked files", reference.seconds);
                found.insert(name, reference);
            }
            None if hand.is_some() => {
                bail!(
                    "The hand-picked files of \"{name}\" in [cloning.references] give less than {} s of usable audio",
                    cloning::MIN_SECONDS
                )
            }
            Some(reference) if !is_group && !explicit && reference.seconds < min_unique => {
                log::debug!("voices: reference {name}: only {:.1} s, thus the voice of its race", reference.seconds);
                short += 1;
            }
            Some(reference) => {
                log::debug!("voices: reference {name}: {:.1} s: {}", reference.seconds, reference.text);
                found.insert(name, reference);
            }
            None => log::debug!(
                "voices: reference {name}: the game has less than {} s of usable clips",
                cloning::MIN_SECONDS
            ),
        }
    }
    let mut unique = 0;
    if vcfg.cloning.unique_actors {
        for name in found.keys().filter(|n| !n.contains('/')) {
            let ids = std::iter::once(name).chain(copies.iter().filter(|(_, f)| *f == name).map(|(c, _)| c));
            for id in ids {
                if !vcfg.actors.contains_key(id) {
                    vcfg.actors.insert(id.clone(), ORIGINAL.to_string());
                    unique += (id == name) as usize;
                }
            }
        }
    }
    log::info!("voices: {} voices cloned from the voice files of the game ({unique} unique characters)", found.len());
    if short > 0 {
        log::info!(
            "voices: {short} characters have less than {min_unique} s of usable voice files (unique_min_seconds), \
             thus they get the voice of their race and sex"
        );
    }
    Ok((found, copies))
}

/// The clips of `[cloning.references]` by reference name. A copy of a character gets the name of its first ID.
/// Stop if a name is not a race and sex or an actor, or a file is not a usable voiced line of the load order.
fn picked_clips(
    order: &LoadOrder,
    vcfg: &VoiceConfig,
    all: &BTreeMap<String, Vec<Clip>>,
    copies: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<Clip>>> {
    let mut picked = BTreeMap::new();
    for (name, files) in &vcfg.cloning.references {
        if !name.contains('/') && !order.npcs.contains_key(name) && !order.creatures.contains(name) {
            bail!(
                "\"{name}\" in [cloning.references] is not a race and sex (for example \"dark elf/m\") or the ID of \
                 an NPC or creature"
            );
        }
        match cloning::pick(all, files) {
            Ok(list) => {
                picked.insert(copies.get(name).cloned().unwrap_or_else(|| name.clone()), list);
            }
            Err(unknown) => bail!(
                "These files of \"{name}\" in [cloning.references] are not voiced lines of the load order that mwpipe \
                 can use (a greeting, a topic or a Say in a script, with 3 or more words and no text macros):\n  {}",
                unknown.join("\n  ")
            ),
        }
    }
    Ok(picked)
}

/// The speakers of the cloned voices that have lines to make: give their references to the TTS service. Stop if
/// the user did not give the consent.
fn speakers(
    jobs: &indexmap::IndexMap<voices::Dir, voices::generate::Job>,
    cache: &std::path::Path,
    references: &BTreeMap<String, Reference>,
    vcfg: &VoiceConfig,
    cloner: &dyn Cloner,
    consent: bool,
    server: &Server,
) -> Result<Speakers> {
    let prefix = format!("{ORIGINAL}:");
    let selection = voices::generate::select(jobs, vcfg, cache);
    let mut todo = selection
        .jobs()
        .filter_map(|job| job.voice.strip_prefix(&prefix).map(|name| (job.voice.clone(), name.to_string())))
        .collect::<Vec<_>>();
    todo.sort();
    todo.dedup();
    let mut speakers = Speakers::new();
    if todo.is_empty() {
        return Ok(speakers);
    }
    if !consent {
        bail!(
            "The voice '{ORIGINAL}' clones the voices of the game: mwpipe gives clips of them to your TTS service. \
             If you have the right to do this, set {CONSENT_VAR}=yes in .env, then run the step again. Or set \
             other voices in voices.toml."
        );
    }
    for (voice, name) in todo {
        let Some(reference) = references.get(&name) else { continue };
        speakers.insert(voice, cloner.speaker(vcfg, server, reference)?);
    }
    Ok(speakers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openmw_cfg::OpenMWConfig;
    use crate::pipeline::Options;
    use crate::settings::Settings;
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
    const CONFIG: &str = "[lines]\ngreetings_only = false\nplayer_ranks = true\n[tts]\nendpoint = \"http://tts/v1\"\n[voices]\ndefault = \"n\"\n";

    /// Morrowind.esm with lines 1 and 2, VoV with files for both, and a mod that changes line 2 and adds line 3.
    fn setup(dir: &Path) -> Settings {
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

    fn run(s: &Settings, tts: &FakeTts) -> Result<()> {
        run_with(s, tts, &FakeCloner::default(), true)
    }

    fn run_with(s: &Settings, tts: &FakeTts, cloner: &FakeCloner, consent: bool) -> Result<()> {
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.voices_with(tts, cloner, consent)).0
    }

    fn output(s: &Settings) -> Vec<(String, String)> {
        let base = s.voices_dir().join("Sound/Vo/AIV");
        walk_files(&base)
            .iter()
            .map(|p| {
                let rel = p.strip_prefix(&base).unwrap().display().to_string();
                (rel, fs::read_to_string(p).unwrap())
            })
            .collect()
    }

    #[rstest]
    fn makes_new_and_changed_lines_and_removes_old_files(dir: TempDir) {
        let s = setup(dir.path());
        let tts = FakeTts::default();
        run(&s, &tts).unwrap();
        let expected = [("nord/m/2.mp3", "Goodbye."), ("nord/m/3.mp3", "New line.")];
        assert_eq!(output(&s), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(OpenMWConfig::load(&s.openmw_cfg).unwrap().data.last(), Some(&s.voices_dir()));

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

    /// The output of `setup` on computer A, exported and imported on computer B.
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
        capture_logs(|| ws(&b).import_voices(zip.to_str().unwrap())).0.unwrap();
        assert!(output(&b).is_empty() && !b.cache_dir.join("voices").exists());
        b.dry_run = false;
        let (result, logs) = capture_logs(|| ws(&b).import_voices(zip.to_str().unwrap()));
        result.unwrap();
        let expected = [("nord/m/2.mp3", "ID3 Goodbye."), ("nord/m/3.mp3", "ID3 New line.")];
        assert_eq!(output(&b), expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(OpenMWConfig::load(&b.openmw_cfg).unwrap().data.last(), Some(&b.voices_dir()));
        assert!(!logs.iter().any(|(_, line)| line.contains("no audio")), "{logs:?}");

        // B has a line that A did not make: the import places the other files and names the gap
        let changed = [dial("t", 0), info("2", "Goodbye.", -1, &[(b"RNAM", "Nord")]), info("4", "Other.", -1, &[])];
        plugin(&b.mods_dir.join("Mod/Mod.esp"), &changed);
        let (result, logs) = capture_logs(|| ws(&b).import_voices(zip.to_str().unwrap()));
        result.unwrap();
        assert_eq!(output(&b).len(), 1);
        assert!(logs.iter().any(|(_, line)| line.contains("1 files have no audio in the cache")), "{logs:?}");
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
        let logs = capture_logs(|| ws(&b).import_voices(zip.to_str().unwrap())).1;
        assert!(logs.iter().any(|(_, line)| line.contains("is not the same as")), "{logs:?}");
    }

    #[rstest]
    fn dry_run_makes_nothing(dir: TempDir) {
        let mut s = setup(dir.path());
        s.dry_run = true;
        let tts = FakeTts::default();
        run(&s, &tts).unwrap();
        assert!(tts.calls.lock().unwrap().is_empty() && output(&s).is_empty());
    }

    #[rstest]
    #[case::no_vov("", "Voices of Vvardenfell")]
    #[case::no_voice(&format!("{LINES}[tts]\nendpoint = \"http://tts/v1\"\n[voices]\n\"nord/f\" = \"x\"\n"), "nord/m: 2 files")]
    #[case::no_config("-", "needs")]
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
        fs::create_dir_all(s.voices_dir()).unwrap();
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.configure()).0.unwrap();
        let data = OpenMWConfig::load(&s.openmw_cfg).unwrap().data;
        assert_eq!(data[data.len() - 2..], [s.generated_dir.clone(), s.voices_dir()]);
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
}
