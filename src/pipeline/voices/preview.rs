//! `voices preview`: the files that the filters select in the folder of the user (see `crate::voices::preview`).

use crate::bail;
use crate::util::{Reports, Result, check_writable};
use crate::voices::filter::Filter;
use crate::voices::preview::{check_folder, entries, report, write_folder};

use super::{NO_FILES, PROFILES, Services};
use crate::pipeline::Workspace;

impl Workspace {
    /// Make the files of the filter, and write them with an `index.html` to the preview folder. The files stay in
    /// the cache. This does not change `GeneratedVoices/`, the manifest, the measured rate or openmw.cfg.
    pub fn preview_voices(&self, reports: &mut Reports, filter: &Filter) -> Result<()> {
        let (tts, cloner, consent) = self.http_services()?;
        self.preview_with(reports, filter, Services { tts: &tts, cloner: &cloner, consent })
    }

    fn preview_with(&self, reports: &mut Reports, filter: &Filter, services: Services) -> Result<()> {
        let folder = &self.settings.voice_preview_dir;
        let cfg = self.load_cfg()?;
        let mut scan = self.scan_voices(&cfg, &self.game_dirs(&cfg)?)?;
        filter.apply(&mut scan.plan, &scan.order)?;
        let (jobs, _) = scan.jobs(reports)?;
        if jobs.is_empty() {
            bail!("The preview has no files: {NO_FILES}");
        }
        if self.settings.dry_run {
            report(reports, &entries(&jobs, &scan.plan, &scan.order, None));
            log::info!("[dry-run] voices: no files generated");
            return Ok(());
        }
        let cache = self.settings.voices_cache();
        // find a problem with the folders before the work of the TTS service
        check_folder(folder)?;
        check_writable(folder, &[])?;
        check_writable(&cache, &[])?;
        check_writable(&self.settings.state_dir, &[PROFILES])?;
        let (plan, order) = (std::mem::take(&mut scan.plan), std::mem::take(&mut scan.order));
        let inputs = self.inputs(scan, jobs);
        inputs.generate(services)?;
        let entries = entries(&inputs.jobs, &plan, &order, Some(&cache));
        write_folder(folder, &inputs.jobs, &entries, &cache)?;
        report(reports, &entries);
        let missing = entries.iter().filter(|entry| entry.file.is_none()).count();
        if missing > 0 {
            log::warn!(
                "voices: {missing} files have no audio, because their texts failed or the limit (--limit, or limit in \
                 [lines]) is too small. Run the command again to try them again."
            );
        }
        log::info!(
            "voices: {} files and index.html in {} (the folder VOICE_PREVIEW_DIR, default ./voice-preview)",
            entries.len() - missing,
            folder.display()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::MANIFEST;
    use super::super::tests::{CONFIG, output, run, setup};
    use super::*;
    use crate::pipeline::Options;
    use crate::settings::Settings;
    use crate::testutil::{capture_reports, dir, names_in, touch};
    use crate::util::capture_logs;
    use crate::voices::cloning::tests::FakeCloner;
    use crate::voices::filter::tests::filter;
    use crate::voices::tts::tests::FakeTts;
    use rstest::rstest;
    use std::fs;
    use tempfile::TempDir;

    /// Run `voices preview`. Return the result and the output (`json`: as `--json`).
    fn preview(s: &Settings, filter: &Filter, tts: &FakeTts, json: bool) -> (Result<()>, String) {
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let services = Services { tts, cloner: &FakeCloner::default(), consent: true };
        capture_logs(|| capture_reports(json, |reports| ws.preview_with(reports, filter, services))).0
    }

    fn line(id: &str) -> Filter {
        filter(&[("--line", id)])
    }

    /// `setup`, with a voice of its own for the NPC a: its lines have files in nord/m/a.
    fn setup_actor(dir: &TempDir) -> Settings {
        let s = setup(dir.path());
        touch(&s.config_dir.join("voices.toml"), format!("{CONFIG}[actors]\na = \"own\"\n").as_bytes());
        s
    }

    #[rstest]
    #[case::line(line("3"), &["0001-nord-m-3.mp3"], &["New line."])]
    #[case::actor(filter(&[("--actor", "A")]), &["0001-nord-m-a-3.mp3"], &["New line."])]
    fn makes_only_the_files_of_the_filter(
        dir: TempDir,
        #[case] filter: Filter,
        #[case] files: &[&str],
        #[case] texts: &[&str],
    ) {
        // only an actor in [actors] has files of its own
        let s = if !filter.actors.is_empty() { setup_actor(&dir) } else { setup(dir.path()) };
        let cfg = fs::read(&s.openmw_cfg).unwrap();
        let tts = FakeTts::default();
        preview(&s, &filter, &tts, false).0.unwrap();
        let mut expected: Vec<&str> = files.to_vec();
        expected.push("index.html");
        assert_eq!(names_in(&s.voice_preview_dir), expected);
        let read = |name: &str| fs::read_to_string(s.voice_preview_dir.join(name)).unwrap();
        assert_eq!(files.iter().map(|f| read(f)).collect::<Vec<_>>(), texts);
        let page = read("index.html");
        assert!(files.iter().chain(texts).all(|t| page.contains(t)), "{page}");
        // no change of the files of the step
        assert!(output(&s).is_empty() && !s.voices_dir().exists() && !s.state_dir.join(MANIFEST).exists());
        assert_eq!(fs::read(&s.openmw_cfg).unwrap(), cfg);
    }

    /// The page has all files of the filter, and the warning gives the number of files without audio.
    #[rstest]
    fn the_flag_limits_the_texts(dir: TempDir) {
        let s = setup(dir.path());
        let ws = Workspace::new(s.clone(), Options { voices_limit: Some(1), ..Options::default() }).unwrap();
        let services = Services { tts: &FakeTts::default(), cloner: &FakeCloner::default(), consent: true };
        let lines = filter(&[("--line", "2"), ("--line", "3")]);
        let ((result, _), logs) =
            capture_logs(|| capture_reports(false, |reports| ws.preview_with(reports, &lines, services)));
        result.unwrap();
        assert_eq!(names_in(&s.voice_preview_dir).len(), 2, "one file and index.html");
        assert!(logs.iter().any(|(_, l)| l.contains("1 files have no audio") && l.contains("--limit")), "{logs:?}");
    }

    #[rstest]
    fn the_step_uses_the_audio_of_the_preview_again(dir: TempDir) {
        let s = setup(dir.path());
        let tts = FakeTts::default();
        preview(&s, &line("3"), &tts, false).0.unwrap();
        run(&s, &tts).unwrap();
        let mut texts: Vec<String> = tts.calls.lock().unwrap().iter().map(|(_, text)| text.clone()).collect();
        texts.sort();
        assert_eq!(texts, ["Goodbye.", "New line."]);
        let manifest = fs::read(s.state_dir.join(MANIFEST)).unwrap();

        // a preview after the step needs no server, replaces the old preview and does not change the manifest
        tts.calls.lock().unwrap().clear();
        preview(&s, &line("2"), &tts, false).0.unwrap();
        assert!(tts.calls.lock().unwrap().is_empty());
        assert_eq!(names_in(&s.voice_preview_dir), ["0001-nord-m-2.mp3", "index.html"]);
        assert_eq!(fs::read(s.state_dir.join(MANIFEST)).unwrap(), manifest);
        assert_eq!(output(&s).len(), 2);
    }

    #[rstest]
    fn dry_run_shows_the_texts_and_makes_no_file(dir: TempDir) {
        let mut s = setup(dir.path());
        s.dry_run = true;
        let tts = FakeTts::default();
        let (result, out) = preview(&s, &line("3"), &tts, false);
        result.unwrap();
        assert!(out.contains("nord/m/3") && out.contains("New line."), "{out}");
        let (result, json) = preview(&s, &line("3"), &tts, true);
        result.unwrap();
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        let entry = &json["voices"]["preview"][0];
        assert_eq!((entry["text"].as_str(), entry["file"].as_str()), (Some("New line."), None));
        assert!(tts.calls.lock().unwrap().is_empty());
        assert!(!s.voice_preview_dir.exists() && !s.cache_dir.join("voices").exists());
    }

    /// Line 1 has a file of VoV. A folder with other files stops the command before the work of the server.
    #[rstest]
    #[case::vov_has_the_file("1", "", None, "makes no file for the line 1")]
    #[case::skipped("3", "\"nord/m\" = \"skip\"\n", None, "The preview has no files")]
    #[case::files_of_the_user("3", "", Some("song.mp3"), "Set VOICE_PREVIEW_DIR to an empty folder")]
    fn errors_come_before_the_work(
        dir: TempDir,
        #[case] id: &str,
        #[case] voices: &str,
        #[case] file: Option<&str>,
        #[case] expected: &str,
    ) {
        let s = setup(dir.path());
        touch(&s.config_dir.join("voices.toml"), format!("{CONFIG}{voices}").as_bytes());
        let file = file.map(|name| touch(&s.voice_preview_dir.join(name), b"music"));
        let tts = FakeTts::default();
        let err = preview(&s, &line(id), &tts, false).0.unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
        assert!(tts.calls.lock().unwrap().is_empty());
        assert!(file.is_none_or(|f| f.is_file()));
    }
}
