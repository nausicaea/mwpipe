//! `voices forget`: remove the audio of the selected files, or the unused audio, from the cache (see
//! `crate::voices::forget`).

use std::collections::HashSet;
use std::path::PathBuf;

use crate::bail;
use crate::openmw_cfg::OpenMWConfig;
use crate::pipeline::Workspace;
use crate::pipeline::plugins::{archive_files, plugins_by_name};
use crate::util::{Reports, Result, check_writable, confirm, file_name};
use crate::voices::config::VoiceConfig;
use crate::voices::estimate::{self, Rate};
use crate::voices::filter::Filter;
use crate::voices::forget::{all_lines, cached_audio, remove, report, report_unused, unused};
use crate::voices::output::{mark_forgotten, shared_files, uninstall};
use crate::voices::transfer::manifest_keys;
use crate::voices::{self, PlanJobs};

use super::{MANIFEST, NO_FILES, RATE, check_missing, has_lines};

/// The arguments of `voices forget`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgetOptions {
    pub filter: Filter,
    /// Remove the audio that nothing uses, and not the audio of the filter.
    pub unused: bool,
    /// Remove also the files of the filter from the voices directory.
    pub uninstall: bool,
    /// Do not ask.
    pub yes: bool,
}

/// Ask the user a question. Tests replace it.
type Ask<'a> = &'a dyn Fn(&str) -> Result<bool>;

impl Workspace {
    pub fn forget_voices(&self, reports: &mut Reports, options: &ForgetOptions) -> Result<()> {
        self.forget_with(reports, options, &confirm)
    }

    fn forget_with(&self, reports: &mut Reports, options: &ForgetOptions, ask: Ask) -> Result<()> {
        let ask = |question: &str| if options.yes { Ok(true) } else { ask(question) };
        let cfg = self.load_cfg()?;
        let data_dirs = self.game_dirs(&cfg)?;
        if options.unused {
            self.forget_unused(reports, &cfg, &data_dirs, &ask)
        } else {
            self.forget_selected(reports, cfg, data_dirs, options, &ask)
        }
    }

    /// Remove the audio of the files of the filter. Mark each installed file that loses its audio, thus the next runs of
    /// the step keep it until there is new audio.
    fn forget_selected(
        &self,
        reports: &mut Reports,
        cfg: OpenMWConfig,
        data_dirs: Vec<PathBuf>,
        options: &ForgetOptions,
        ask: Ask,
    ) -> Result<()> {
        let (cache, out_dir) = (self.settings.voices_cache(), self.settings.voices_dir());
        let manifest = self.settings.state_dir.join(MANIFEST);
        let mut scan = self.scan_voices(&cfg, &data_dirs)?;
        // all files, to find the ones that share audio with the selected files
        let all = voices::make_jobs(&scan.plan, &scan.order, &scan.vcfg, &scan.cloned).jobs;
        options.filter.apply(&mut scan.plan, &scan.order)?;
        let (selected, _) = scan.jobs(reports)?;
        if selected.is_empty() {
            bail!("The filters select no file with audio: {NO_FILES}");
        }
        let audio = cached_audio(&selected, &cache);
        let keys: HashSet<&str> = audio.keys().copied().collect();
        let shared = shared_files(&all, &selected, &manifest, &keys)?;
        report(reports, &selected, &scan.plan, &scan.order, &audio, shared);
        let todo: Vec<_> = audio.values().copied().collect();
        let rate = Rate::load(&self.settings.state_dir.join(RATE))?;
        let title = "voices: estimate of the time to make the audio again";
        estimate::report(reports, rate.as_ref(), &scan.vcfg.tts.model, &todo, title);
        if shared > 0 {
            log::warn!(
                "voices: {shared} files outside the filters use the same audio (the same voice and text). The next \
                 'voices generate' makes the audio again for these files too"
            );
        }
        if self.settings.dry_run {
            log::info!("[dry-run] voices: would remove {} audio files from the cache", audio.len());
            return Ok(());
        }
        if audio.is_empty() && !options.uninstall {
            log::info!("voices: the cache has no audio for the selected files, thus there is nothing to remove");
            return Ok(());
        }
        if shared > 0 && !ask(&format!("Remove the audio that {shared} files outside the filters use too?"))? {
            log::info!("voices: removed nothing");
            return Ok(());
        }
        check_writable(&cache, &[])?;
        check_writable(&self.settings.state_dir, &[MANIFEST])?;
        // the marks first: an interruption then loses no mark
        let marked = mark_forgotten(&all, &manifest, &keys)?;
        remove(audio.values().map(|job| voices::cache::cached(&cache, job)))?;
        log::info!("voices: removed {} audio files from the cache. 'voices generate' makes them again", audio.len());
        if options.uninstall {
            check_writable(&out_dir, &[])?;
            let removed = uninstall(&selected, &out_dir, &manifest)?;
            log::info!("voices: removed {removed} files from {}", out_dir.display());
            self.save_voice_data(cfg, data_dirs)?;
        } else if marked > 0 {
            log::info!(
                "voices: {marked} files in {} keep the old audio until 'voices generate' makes new audio",
                out_dir.display()
            );
        }
        Ok(())
    }

    /// Remove the cache files that neither the manifest nor the settings and the load order use. The values in `[lines]`
    /// do not matter. Stop if the plan of the files is not complete.
    fn forget_unused(&self, reports: &mut Reports, cfg: &OpenMWConfig, data_dirs: &[PathBuf], ask: Ask) -> Result<()> {
        check_complete(cfg, data_dirs)?;
        let cache = self.settings.voices_cache();
        let mut used: HashSet<String> =
            manifest_keys(&self.settings.state_dir.join(MANIFEST))?.keys.into_iter().collect();
        let mut vcfg = VoiceConfig::load(&self.settings.voices_config())?;
        let current = std::mem::replace(&mut vcfg.lines, all_lines(false));
        let mut scan = self.scan_with(cfg, data_dirs, vcfg)?;
        for lines in [all_lines(false), all_lines(true), current] {
            scan.vcfg.lines = lines;
            let plan = voices::plan(&scan.order, &scan.index, &scan.vcfg, &scan.base);
            let PlanJobs { jobs, mut missing, .. } = voices::make_jobs(&plan, &scan.order, &scan.vcfg, &scan.cloned);
            // the step skips the creatures without a voice
            missing.remove(voices::CREATURE);
            check_missing(&missing)?;
            used.extend(jobs.into_values().map(|job| job.key));
        }
        let unused = unused(&cache, &used)?;
        report_unused(reports, &unused);
        if self.settings.dry_run {
            log::info!("[dry-run] voices: would remove {} audio files from the cache", unused.files);
            return Ok(());
        }
        if unused.files == 0 {
            log::info!("voices: the cache has no unused audio");
            return Ok(());
        }
        log::warn!(
            "voices: mwpipe cannot see why audio is not used. It can be the audio of a mod that you removed for a short \
             time, or of a different voice"
        );
        if !ask(&format!("Remove {} unused audio files?", unused.files))? {
            log::info!("voices: removed nothing");
            return Ok(());
        }
        check_writable(&cache, &[])?;
        let count = unused.files;
        remove(unused.paths)?;
        log::info!("voices: removed {count} audio files from the cache");
        Ok(())
    }
}

/// Stop if a data directory, a plugin or an archive of openmw.cfg is missing: the plan of the files is then not
/// complete, and used audio looks unused.
fn check_complete(cfg: &OpenMWConfig, data_dirs: &[PathBuf]) -> Result<()> {
    let plugins = plugins_by_name(data_dirs);
    let archives: HashSet<String> =
        archive_files(&cfg.archives, data_dirs).iter().map(|path| file_name(path).to_lowercase()).collect();
    let missing: Vec<String> = data_dirs
        .iter()
        .filter(|dir| !dir.is_dir())
        .map(|dir| format!("data={}", dir.display()))
        .chain(
            cfg.archives
                .iter()
                .filter(|name| !archives.contains(&name.to_lowercase()))
                .map(|name| format!("fallback-archive={name}")),
        )
        .chain(
            cfg.content
                .iter()
                .filter(|name| has_lines(name.as_ref()) && !plugins.contains_key(&name.to_lowercase()))
                .map(|name| format!("content={name}")),
        )
        .collect();
    if !missing.is_empty() {
        bail!(
            "Entries of openmw.cfg are missing. Without them, mwpipe cannot see which audio is not used. mwpipe removed \
             nothing. Install the files, or remove the entries:\n  {}",
            missing.join("\n  ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::{CONFIG, output, run, setup, voice_data};
    use super::*;
    use crate::settings::Settings;
    use crate::testutil::{capture_reports, dir, names_in, touch};
    use crate::util::capture_logs;
    use crate::voices::filter::tests::filter;
    use crate::voices::tts::tests::FakeTts;
    use rstest::rstest;
    use std::cell::RefCell;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    /// A command with its output: the result, the report, the questions and the log.
    struct Output {
        result: Result<()>,
        report: String,
        questions: Vec<String>,
        logs: Vec<String>,
    }

    impl Output {
        fn logged(&self, text: &str) -> bool {
            self.logs.iter().any(|line| line.contains(text))
        }
    }

    /// Run the command. `answer`: the answer of the user, or None without a terminal.
    fn forget(s: &Settings, options: &ForgetOptions, answer: Option<bool>) -> Output {
        let questions = RefCell::new(Vec::new());
        let ask = |question: &str| {
            questions.borrow_mut().push(question.to_string());
            answer.ok_or_else(|| crate::util::Error::new("no terminal"))
        };
        let ws = Workspace::new(s.clone(), Default::default()).unwrap();
        let ((result, report), logs) =
            capture_logs(|| capture_reports(false, |reports| ws.forget_with(reports, options, &ask)));
        let logs = logs.into_iter().map(|(_, line)| line).collect();
        Output { result, report, questions: questions.into_inner(), logs }
    }

    fn options(flags: &[(&str, &str)]) -> ForgetOptions {
        ForgetOptions { filter: filter(flags), ..Default::default() }
    }

    /// `setup` after a run of the step: lines 2 ("Goodbye.") and 3 ("New line.") have audio.
    fn made(dir: &TempDir) -> Settings {
        let s = setup(dir.path());
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(cache_files(&s), 2);
        s
    }

    /// `made`, but lines 2 and 3 have the same text, thus one audio file.
    fn made_shared(dir: &TempDir) -> Settings {
        let s = setup(dir.path());
        config(&s, "[overrides]\n\"New line.\" = \"Goodbye.\"\n");
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(cache_files(&s), 1);
        s
    }

    fn config(s: &Settings, more: &str) {
        fs::write(s.config_dir.join("voices.toml"), format!("{CONFIG}{more}")).unwrap();
    }

    fn cache_files(s: &Settings) -> usize {
        names_in(&s.voices_cache()).len()
    }

    /// The keys of the manifest, "" for a marked file.
    fn marks(s: &Settings) -> usize {
        fs::read_to_string(s.state_dir.join(MANIFEST)).unwrap().matches(": \"\"").count()
    }

    fn names(s: &Settings) -> Vec<String> {
        output(s).into_iter().map(|(path, _)| path).collect()
    }

    #[rstest]
    fn removes_the_audio_and_keeps_the_installed_file(dir: TempDir) {
        let s = made(&dir);
        let out = forget(&s, &options(&[("--line", "3")]), None);
        out.result.as_ref().unwrap();
        assert!(out.questions.is_empty());
        assert!(out.report.contains("nord/m/3") && !out.report.contains("nord/m/2"), "{}", out.report);
        assert!(out.logged("1 files in") && out.logged("keep the old audio"), "{:?}", out.logs);
        assert_eq!((cache_files(&s), marks(&s)), (1, 1));
        assert_eq!(names(&s), ["nord/m/2.mp3", "nord/m/3.mp3"]);
    }

    /// The game plays the old audio until there is new audio with the same key.
    #[rstest]
    fn a_marked_file_stays_until_there_is_new_audio(dir: TempDir) {
        let s = made(&dir);
        forget(&s, &options(&[("--plugin", "Mod.esp"), ("--plugin", "Morrowind.esm")]), None).result.unwrap();
        assert_eq!((cache_files(&s), marks(&s)), (0, 2));
        for path in crate::util::walk_files(&s.voices_dir()) {
            fs::write(path, "old").unwrap();
        }
        let files = || output(&s).into_iter().map(|(_, text)| text).collect::<Vec<_>>();

        // the limit stops the run before line 3
        fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("[tts]", "limit = 1\n[tts]")).unwrap();
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!((files(), marks(&s)), (vec!["Goodbye.".to_string(), "old".to_string()], 1));
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!((files(), marks(&s)), (vec!["Goodbye.".to_string(), "New line.".to_string()], 0));

        // the plan does not have a marked file any more: the step removes it
        forget(&s, &options(&[("--line", "3")]), None).result.unwrap();
        config(&s, "[overrides]\n\"New line.\" = \"\"\n");
        run(&s, &FakeTts::default()).unwrap();
        assert_eq!(names(&s), ["nord/m/2.mp3"]);
    }

    /// `--uninstall` works also for a file that is already forgotten.
    #[rstest]
    fn uninstall_removes_the_installed_files(dir: TempDir, #[values(false, true)] forgotten: bool) {
        let s = made(&dir);
        let mut options = options(&[("--line", "3")]);
        if forgotten {
            forget(&s, &options, None).result.unwrap();
        }
        options.uninstall = true;
        forget(&s, &options, None).result.unwrap();
        assert_eq!((cache_files(&s), marks(&s)), (1, 0));
        assert_eq!(names(&s), ["nord/m/2.mp3"]);
        assert_eq!(voice_data(&s), ["Morrowind.esm.voices"]);
    }

    /// Line 2 uses the audio of line 3, but the filter does not select it.
    #[rstest]
    #[case::yes(Some(true), false, true)]
    #[case::no(Some(false), false, false)]
    #[case::no_terminal(None, false, false)]
    #[case::no_terminal_with_yes(None, true, true)]
    fn shared_audio_needs_a_confirmation(
        dir: TempDir,
        #[case] answer: Option<bool>,
        #[case] yes: bool,
        #[case] removed: bool,
        #[values(false, true)] uninstall: bool,
    ) {
        let s = made_shared(&dir);
        let before = fs::read(s.state_dir.join(MANIFEST)).unwrap();
        let options = ForgetOptions { yes, uninstall, ..options(&[("--line", "3")]) };
        let out = forget(&s, &options, answer);
        assert_eq!(out.result.is_ok(), answer.is_some() || yes);
        assert_eq!(out.questions.len(), usize::from(!yes));
        assert!(out.logged("1 files outside the filters use the same audio"), "{:?}", out.logs);
        if removed {
            // the file outside the filter stays with a mark, also with --uninstall
            assert_eq!((cache_files(&s), marks(&s)), (0, if uninstall { 1 } else { 2 }));
            let expected: &[&str] = if uninstall { &["nord/m/2.mp3"] } else { &["nord/m/2.mp3", "nord/m/3.mp3"] };
            assert_eq!(names(&s), expected);
        } else {
            assert_eq!(cache_files(&s), 1);
            assert_eq!(fs::read(s.state_dir.join(MANIFEST)).unwrap(), before);
            assert_eq!(names(&s).len(), 2);
        }
    }

    #[rstest]
    #[case::filter(options(&[("--line", "3")]))]
    #[case::uninstall(ForgetOptions { uninstall: true, ..options(&[("--line", "3")]) })]
    #[case::unused(ForgetOptions { unused: true, ..Default::default() })]
    fn a_dry_run_reports_and_removes_nothing(dir: TempDir, #[case] options: ForgetOptions) {
        let mut s = made_shared(&dir);
        touch(&unused_file(&s), b"x");
        s.dry_run = true;
        let before = fs::read(s.state_dir.join(MANIFEST)).unwrap();
        let out = forget(&s, &options, None);
        out.result.as_ref().unwrap();
        assert!(!out.report.is_empty() && out.questions.is_empty() && out.logged("would remove 1 audio files"));
        assert_eq!((cache_files(&s), names(&s).len()), (2, 2));
        assert_eq!(fs::read(s.state_dir.join(MANIFEST)).unwrap(), before);
    }

    #[rstest]
    fn a_second_forget_has_nothing_to_remove(dir: TempDir) {
        let s = made(&dir);
        let options = options(&[("--line", "3")]);
        forget(&s, &options, None).result.unwrap();
        let out = forget(&s, &options, None);
        out.result.as_ref().unwrap();
        assert!(out.logged("nothing to remove"), "{:?}", out.logs);
        assert_eq!((cache_files(&s), marks(&s), names(&s).len()), (1, 1, 2));
    }

    #[rstest]
    fn a_filter_without_audio_files_is_an_error(dir: TempDir) {
        let s = made(&dir);
        config(&s, "[overrides]\n\"New line.\" = \"(sighs)\"\n");
        let err = forget(&s, &options(&[("--line", "3")]), None).result.unwrap_err().to_string();
        assert!(err.contains("The filters select no file"), "{err}");
        assert_eq!(cache_files(&s), 2);
    }

    fn unused_file(s: &Settings) -> PathBuf {
        s.voices_cache().join(format!("{}.mp3", "a".repeat(64)))
    }

    fn unused_options(yes: bool) -> ForgetOptions {
        ForgetOptions { unused: true, yes, ..Default::default() }
    }

    #[rstest]
    #[case::yes(Some(true), false, true)]
    #[case::no(Some(false), false, false)]
    #[case::no_terminal(None, false, false)]
    #[case::no_terminal_with_yes(None, true, true)]
    fn unused_audio_always_needs_a_confirmation(
        dir: TempDir,
        #[case] answer: Option<bool>,
        #[case] yes: bool,
        #[case] removed: bool,
    ) {
        let s = made(&dir);
        touch(&unused_file(&s), &[0; 1 << 20]);
        touch(&s.voices_cache().join("notes.mp3"), b"x");
        let out = forget(&s, &unused_options(yes), answer);
        assert_eq!(out.result.is_ok(), answer.is_some() || yes);
        assert!(out.report.contains("files  MiB\n    1  1.0"), "{}", out.report);
        assert_eq!(unused_file(&s).exists(), !removed);
        assert_eq!(cache_files(&s), if removed { 3 } else { 4 });
    }

    /// The audio of the lines that `[lines]` does not select stays, also if the manifest does not have it. So does the
    /// audio of the manifest that the settings do not use.
    #[rstest]
    #[case::greetings_only(&CONFIG.replace("greetings_only = false", "greetings_only = true"), true, 2)]
    #[case::other_sources(&CONFIG.replace("[tts]", "plugins = [\"Mod.esp\"]\n[tts]"), true, 2)]
    #[case::unchanged_lines(&CONFIG.replace("[tts]", "regenerate_changed = false\n[tts]"), true, 2)]
    #[case::manifest(&CONFIG.replace("\"n\"", "\"other\""), false, 2)]
    #[case::other_voice(&CONFIG.replace("\"n\"", "\"other\""), true, 0)]
    fn unused_keeps_the_audio_in_cases_of_doubt(
        dir: TempDir,
        #[case] config: &str,
        #[case] without_manifest: bool,
        #[case] expected: usize,
    ) {
        let s = made(&dir);
        fs::write(s.config_dir.join("voices.toml"), config).unwrap();
        if without_manifest {
            fs::remove_file(s.state_dir.join(MANIFEST)).unwrap();
        }
        forget(&s, &unused_options(true), None).result.unwrap();
        assert_eq!(cache_files(&s), expected);
    }

    /// The ranks of the player change the texts: the audio for both values of `player_ranks` stays.
    #[rstest]
    fn unused_keeps_the_audio_with_and_without_player_ranks(dir: TempDir, #[values(false, true)] ranks: bool) {
        use crate::voices::records::tests::{dial, info, plugin};
        let s = setup(dir.path());
        let line = info("3", "Hail, %PCRank.", -1, &[(b"RNAM", "Nord")]);
        plugin(&s.mods_dir.join("Mod/Mod.esp"), &[dial("t", 0), line]);
        let with = |ranks: bool| CONFIG.replace("player_ranks = true", &format!("player_ranks = {ranks}"));
        fs::write(s.config_dir.join("voices.toml"), with(ranks)).unwrap();
        run(&s, &FakeTts::default()).unwrap();
        let count = cache_files(&s);
        assert!(count > 0);
        fs::write(s.config_dir.join("voices.toml"), with(!ranks)).unwrap();
        fs::remove_file(s.state_dir.join(MANIFEST)).unwrap();
        forget(&s, &unused_options(true), None).result.unwrap();
        assert_eq!(cache_files(&s), count);
    }

    #[rstest]
    #[case::plugin(|s: &Settings| fs::remove_file(s.mods_dir.join("Mod/Mod.esp")).unwrap(), "content=Mod.esp")]
    #[case::data(|s: &Settings| fs::remove_dir_all(s.mods_dir.join("Mod")).unwrap(), "data=")]
    #[case::archive(|s: &Settings| add_line(&s.openmw_cfg, "fallback-archive=Gone.bsa"), "fallback-archive=Gone.bsa")]
    #[case::voice(
        |s: &Settings| fs::write(s.config_dir.join("voices.toml"), CONFIG.replace("default", "\"orc/m\"")).unwrap(),
        "These voices are missing"
    )]
    fn unused_stops_if_the_plan_is_not_complete(dir: TempDir, #[case] change: fn(&Settings), #[case] expected: &str) {
        let s = made(&dir);
        touch(&unused_file(&s), b"x");
        change(&s);
        let err = forget(&s, &unused_options(true), None).result.unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
        assert_eq!(cache_files(&s), 3);
    }

    fn add_line(path: &Path, line: &str) {
        fs::write(path, format!("{}\n{line}\n", fs::read_to_string(path).unwrap())).unwrap();
    }
}
