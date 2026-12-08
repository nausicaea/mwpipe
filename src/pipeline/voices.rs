//! The voices step: generate Voices of Vvardenfell files for the lines that have none (see `crate::voices`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::bail;
use crate::settings::read_tts_key;
use crate::util::{Result, ext_lower, file_name, sorted_dir};
use crate::voices::config::VoiceConfig;
use crate::voices::generate::{HttpTts, Tts, apply, needs_generation, run_jobs};
use crate::voices::records::read_load_order;
use crate::voices::{self, VOV_CONTENT, VOV_SCRIPT};

use super::Workspace;
use super::plugins::plugins_by_name;

impl Workspace {
    pub fn voices(&self) -> Result<()> {
        self.voices_with(&HttpTts::new(read_tts_key()?))
    }

    pub(super) fn voices_with(&self, tts: &dyn Tts) -> Result<()> {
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
        let vcfg = VoiceConfig::load(&self.settings.config_dir.join("voices.toml"))?;
        let available = plugins_by_name(&data_dirs);
        let plugins: Vec<PathBuf> = cfg
            .content
            .iter()
            .filter_map(|c| available.get(&c.to_lowercase()))
            .filter(|p| matches!(ext_lower(p).as_str(), ".esm" | ".esp" | ".omwaddon" | ".omwgame"))
            .cloned()
            .collect();
        let wanted: HashSet<String> = cfg.archives.iter().map(|a| a.to_lowercase()).collect();
        let archives: Vec<PathBuf> = data_dirs
            .iter()
            .filter(|d| d.is_dir())
            .flat_map(|d| sorted_dir(d))
            .filter(|p| p.is_file() && wanted.contains(&file_name(p).to_lowercase()))
            .collect();

        log::info!("voices: reading {} plugins", plugins.len());
        let order = read_load_order(&plugins)?;
        let base =
            if vcfg.lines.regenerate_changed { voices::base_texts(&available, &cfg.content)? } else { HashMap::new() };
        let plan = voices::plan(&order, &voices::voice_index(&data_dirs, &archives), &vcfg, &base);
        let (jobs, mut missing) = voices::make_jobs(&plan, &order, &vcfg);
        if let Some(creature) = missing.remove("creature") {
            log::info!(
                "voices: {} creature lines skipped (set 'creature' in [voices], or the creature in [actors])",
                creature.len()
            );
        }
        if !missing.is_empty() {
            let lines: Vec<String> = missing
                .iter()
                .map(|(name, paths)| format!("  {name}: {} files, for example {}", paths.len(), paths[0]))
                .collect();
            bail!(
                "voices.toml has no voice for these race/sex combinations. Add them to [voices], or set 'default':\n{}",
                lines.join("\n")
            );
        }
        voices::report(&plan, &jobs);
        if self.settings.dry_run {
            log::info!("[dry-run] voices: no files generated");
            return Ok(());
        }
        let cache = self.settings.cache_dir.join("voices");
        if needs_generation(&jobs, &cache) {
            tts.check(&vcfg.tts)?;
        }
        let failed = run_jobs(&jobs, &vcfg, &cache, tts)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openmw_cfg::OpenMWConfig;
    use crate::pipeline::Options;
    use crate::settings::Settings;
    use crate::testutil::{dir, settings, touch};
    use crate::util::{capture_logs, walk_files};
    use crate::voices::generate::tests::FakeTts;
    use crate::voices::records::tests::{dial, info, npc, plugin};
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
        let ws = Workspace::new(s.clone(), Options::default()).unwrap();
        capture_logs(|| ws.voices_with(tts)).0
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
}
