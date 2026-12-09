//! The voices step: generate Voices of Vvardenfell files for the lines that have none (see `crate::voices`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use crate::bail;
use crate::settings::read_tts_key;
use crate::util::{Result, ext_lower, file_name, sorted_dir};
use crate::voices::cloning::{self, CONSENT_VAR, Cloner, HttpCloner, Reference, Sounds};
use crate::voices::config::{ORIGINAL, VoiceConfig};
use crate::voices::generate::{HttpTts, Speakers, Tts, apply, needs_generation, run_jobs};
use crate::voices::records::{LoadOrder, read_load_order};
use crate::voices::{self, VOV_CONTENT, VOV_SCRIPT};

use super::Workspace;
use super::plugins::plugins_by_name;

impl Workspace {
    pub fn voices(&self) -> Result<()> {
        let key = read_tts_key()?;
        let cloner = HttpCloner::new(key.clone(), self.settings.state_dir.join("voice-profiles.json"));
        let consent = cloning::consent_given(std::env::var(CONSENT_VAR).ok().as_deref());
        self.voices_with(&HttpTts::new(key), &cloner, consent)
    }

    /// `consent`: the user allows mwpipe to give clips of the game voices to the TTS service, to clone them.
    pub(super) fn voices_with(&self, tts: &dyn Tts, cloner: &dyn Cloner, consent: bool) -> Result<()> {
        let mut cfg = self.load_cfg()?;
        let out_dir = self.settings.voices_dir();
        let data_dirs: Vec<PathBuf> = cfg.data.iter().filter(|d| **d != out_dir).cloned().collect();
        if voices::find_vov(&data_dirs).is_none() {
            bail!(
                "The voices step needs Kezyma's Voices of Vvardenfell, but no data= directory has {VOV_SCRIPT}. \
                 Add VoV to the collection, or run without --voices."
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
        let (references, copies) = references(&order, &mut vcfg, &data_dirs, &archives);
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
        if needs_generation(&jobs, &cache) {
            tts.check(&vcfg.tts)?;
        }
        let speakers = speakers(&jobs, &cache, &references, &vcfg, cloner, consent)?;
        let failed = run_jobs(&jobs, &vcfg, &cache, tts, &speakers)?;
        let (placed, removed) = apply(&jobs, &cache, &out_dir, &self.settings.state_dir.join("voices.json"))?;
        log::info!("voices: {placed} files in {}, {removed} old files removed", out_dir.display());
        if !failed.is_empty() {
            // one text can be the audio of many files: count the files, not the texts
            log::warn!(
                "voices: {} files have no audio, because {} texts failed. Run the step again to try them again.",
                jobs.len() - placed,
                failed.len()
            );
        }
        if !cfg.data.contains(&out_dir) {
            cfg.data.push(out_dir); // the highest priority
            self.save_cfg(&cfg)?;
        }
        Ok(())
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
/// own gets the voice `original` in `[actors]` (if voices.toml does not set it).
fn references(
    order: &LoadOrder,
    vcfg: &mut VoiceConfig,
    data_dirs: &[PathBuf],
    archives: &[PathBuf],
) -> (BTreeMap<String, Reference>, BTreeMap<String, String>) {
    let mut found = BTreeMap::new();
    if !vcfg.uses_cloning() {
        return (found, BTreeMap::new());
    }
    let groups = vcfg.voices.values().any(|v| v == ORIGINAL);
    let sounds = Sounds::new(data_dirs, archives);
    let mut clips = cloning::find_clips(order);
    clips.retain(|name, _| name.contains('/') || order.in_world(name));
    let copies = cloning::merge_copies(order, &mut clips);
    if !copies.is_empty() {
        log::info!("voices: {} actor IDs are copies of other characters and share their voices", copies.len());
        for (copy, first) in &copies {
            log::debug!("voices: {copy} has the voice of {first}");
        }
    }
    let original = |name: &str| vcfg.actors.get(name).is_some_and(|v| v == ORIGINAL);
    let min_unique = vcfg.cloning.unique_min_seconds.min(vcfg.cloning.reference_seconds);
    let mut short = 0;
    for (name, clips) in clips {
        let is_group = name.contains('/');
        // a character that voices.toml sets to "original"; the others come from unique_actors
        let explicit =
            !is_group && (original(&name) || copies.iter().any(|(copy, first)| *first == name && original(copy)));
        let wanted = if is_group { groups } else { vcfg.cloning.unique_actors || explicit };
        if !wanted {
            continue;
        }
        match cloning::build(&name, &clips, &sounds, vcfg.cloning.reference_seconds) {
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
    (found, copies)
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
        speakers.insert(voice, cloner.speaker(vcfg, reference)?);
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

    const CONFIG: &str = "[tts]\nendpoint = \"http://tts/v1\"\n[voices]\ndefault = \"n\"\n";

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
    #[case::no_voice("[tts]\nendpoint = \"http://tts/v1\"\n[voices]\n\"nord/f\" = \"x\"\n", "nord/m: 2 files")]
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
            let config = format!("[tts]\nendpoint = \"http://tts/v1\"\n{cloning}{voices}\n");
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
