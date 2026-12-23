//! The commands that work on the files of the voices step and make no lines: `voices post-process`, `voices export`,
//! `voices import` and `voices purge-profiles`.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::bail;
use crate::pipeline::Workspace;
use crate::util::{Context, Reports, Result};
use crate::voices::cloning::HttpCloner;
use crate::voices::output::copy_again;
use crate::voices::post_process::post_process_cache;
use crate::voices::transfer::{self, STDIO};

use super::{MANIFEST, PROFILES};

impl Workspace {
    /// Set the peak of the files in the cache to −1 dBFS, with `without_breaths` also remove their breaths, and copy the
    /// changed files to the voices directory again (`voices post-process`, ADR-0019 and ADR-0025). This command does
    /// not use a TTS service.
    pub fn post_process_voices(&self, without_breaths: bool) -> Result<()> {
        let cache = self.settings.voices_cache();
        let dry_run = self.settings.dry_run;
        let result = post_process_cache(&cache, without_breaths, dry_run)?;
        if let Some((name, err)) = result.failed.first() {
            log::warn!(
                "voices: {} files in the cache stay as they are, because they are not MP3 files that mwpipe can \
                 read (for example {name}: {err})",
                result.failed.len()
            );
        }
        let (changed, with_breaths, kept) = (result.changed.len(), result.with_breaths, result.kept);
        if with_breaths > 0 && !without_breaths {
            log::info!(
                "voices: {with_breaths} files have breaths (short, quiet sounds before the speech). To remove them, use \
                 --remove-breaths"
            );
        }
        let removed = if without_breaths { format!(" ({with_breaths} with breaths)") } else { String::new() };
        if dry_run {
            log::info!("[dry-run] voices: would change {changed} files{removed}, {kept} files need no change");
            return Ok(());
        }
        let out_dir = self.settings.voices_dir();
        let copied = copy_again(&cache, &out_dir, &self.settings.state_dir.join(MANIFEST), &result.changed)?;
        log::info!(
            "voices: changed {changed} files in the cache{removed}, {kept} files need no change, {copied} files copied \
             again to {}",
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

    /// Write the generated voices to a ZIP file (`-`: stdout), for `voices import` on another computer.
    pub fn export_voices(&self, dest: &str) -> Result<()> {
        let (manifest, cache) = (self.settings.state_dir.join(MANIFEST), self.settings.voices_cache());
        let config = self.settings.voices_config();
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
        let cache = self.settings.voices_cache();
        let imported = transfer::import(file, &cache, limit, self.settings.dry_run)?;
        let verb = if self.settings.dry_run { "[dry-run] voices: would import" } else { "voices: imported" };
        log::info!("{verb} {} files, {} files were in the cache already", imported.added, imported.known);
        if imported.skipped > 0 {
            log::warn!("voices: {} entries of the import are not voice files of mwpipe", imported.skipped);
        }
        let config = self.settings.voices_config();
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
}

#[cfg(test)]
mod tests {
    use super::super::tests::{CONFIG, output, run, setup, voice_data};
    use super::*;
    use crate::pipeline::Options;
    use crate::settings::Settings;
    use crate::testutil::{dir, no_reports, tone, touch};
    use crate::util::{capture_logs, walk_files};
    use crate::voices::records::tests::{dial, info, plugin};
    use crate::voices::tts::tests::FakeTts;
    use rstest::rstest;
    use tempfile::TempDir;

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

    /// `voices post-process` sets the peak of the cache files and copies them to the voices directory again.
    #[rstest]
    fn post_process_changes_the_cache_and_the_voices_directory(dir: TempDir) {
        let s = setup(dir.path());
        run(&s, &FakeTts::default()).unwrap();
        // the files of an older mwpipe: quiet MP3 files of the server
        let quiet = crate::voices::audio::encode_mp3(&tone(24_000, 0.5, 0.05)).unwrap();
        let cache = walk_files(&s.cache_dir.join("voices"));
        cache.iter().for_each(|file| fs::write(file, &quiet).unwrap());
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        let (result, logs) = capture_logs(|| ws.post_process_voices(false));
        result.unwrap();
        assert!(logs.iter().any(|(_, line)| line.contains("changed 2 files in the cache")), "{logs:?}");
        let louder = fs::read(&cache[0]).unwrap();
        assert_ne!(louder, quiet);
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
}
