//! `voices forget`: remove audio from the cache, so that the next `voices generate` makes it again (ADR-0026).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::Serialize;

use crate::util::{Align, Context, Reports, Result, Table, file_name, sorted_dir};

use super::cache::{Job, cached, is_cache_name};
use super::config::{LineConfig, SkipMacros};
use super::preview::speaker_name;
use super::records::LoadOrder;
use super::{Dir, Plan};

/// The report of the selected files (`voices.forget` in the JSON of `--json`).
#[derive(Debug, Serialize)]
pub struct Forget {
    pub files: Vec<Entry>,
    /// The number of cache files to remove. Files with the same voice and text share one.
    pub cache_files: usize,
    /// The number of files outside the filters that use the same cache files.
    pub shared_files: usize,
}

/// One selected file.
#[derive(Debug, Serialize)]
pub struct Entry {
    /// The path below Sound/Vo/AIV, without `.mp3`.
    pub path: String,
    pub speaker: String,
    pub voice: String,
    /// The text that the TTS service gets.
    pub text: String,
    /// True if the cache has audio for the file.
    pub cached: bool,
}

/// The audio of the selected jobs that is in the cache: the first job of each cache key.
pub fn cached_audio<'a>(selected: &'a IndexMap<Dir, Job>, cache: &Path) -> IndexMap<&'a str, &'a Job> {
    let mut audio: IndexMap<&str, &Job> = IndexMap::new();
    for job in selected.values().filter(|job| cached(cache, job).is_file()) {
        audio.entry(job.key.as_str()).or_insert(job);
    }
    audio
}

/// Report the selected files, before the command removes their audio.
pub fn report(
    reports: &mut Reports,
    selected: &IndexMap<Dir, Job>,
    plan: &Plan,
    order: &LoadOrder,
    audio: &IndexMap<&str, &Job>,
    shared_files: usize,
) {
    let files = selected
        .iter()
        .map(|(target, job)| Entry {
            path: target.join("/"),
            speaker: plan.targets.get(target).map(|info| speaker_name(info, target, order)).unwrap_or_default(),
            voice: job.voice.clone(),
            text: job.text.clone(),
            cached: audio.contains_key(job.key.as_str()),
        })
        .collect();
    let forget = Forget { files, cache_files: audio.len(), shared_files };
    let title = format!(
        "voices: the {} selected files. They have {} audio files in the cache",
        forget.files.len(),
        forget.cache_files
    );
    reports.write("voices.forget", &title, &forget, || {
        let mut table = Table::new(&[
            ("file", Align::Left),
            ("speaker", Align::Left),
            ("voice", Align::Left),
            ("in cache", Align::Left),
            ("text", Align::Left),
        ]);
        for entry in &forget.files {
            let cached = if entry.cached { "yes" } else { "no" };
            table.row([&entry.path, &entry.speaker, &entry.voice, cached, &entry.text]);
        }
        table.render()
    });
}

/// The settings of `[lines]` that select all lines, for `--unused`. The ranks of the player change the texts, thus
/// both values of `player_ranks` are necessary.
pub fn all_lines(player_ranks: bool) -> LineConfig {
    LineConfig {
        regenerate_changed: true,
        greetings_only: false,
        skip_macros: SkipMacros::All(false),
        player_ranks,
        limit: 0,
        plugins: Vec::new(),
    }
}

/// The cache files that nothing uses (`voices.unused` in the JSON of `--json`).
#[derive(Debug, Default, Serialize)]
pub struct Unused {
    pub files: usize,
    pub bytes: u64,
    #[serde(skip)]
    pub paths: Vec<PathBuf>,
}

/// The cache files whose key is not in `used`. Ignore the files that do not have the name of a cache file.
pub fn unused(cache: &Path, used: &HashSet<String>) -> Result<Unused> {
    let mut unused = Unused::default();
    for path in sorted_dir(cache) {
        let name = file_name(&path);
        if !is_cache_name(&name) || used.contains(name.trim_end_matches(".mp3")) || !path.is_file() {
            continue;
        }
        unused.files += 1;
        unused.bytes += fs::metadata(&path).ctx(&path)?.len();
        unused.paths.push(path);
    }
    Ok(unused)
}

/// Report the number and the size of the unused files.
pub fn report_unused(reports: &mut Reports, unused: &Unused) {
    reports.write("voices.unused", "voices: the audio in the cache that nothing uses", unused, || {
        let mut table = Table::new(&[("files", Align::Right), ("MiB", Align::Right)]);
        table.row([unused.files.to_string(), format!("{:.1}", unused.bytes as f64 / f64::from(1 << 20))]);
        table.render()
    });
}

/// Remove files from the cache.
pub fn remove(paths: impl IntoIterator<Item = PathBuf>) -> Result<()> {
    paths.into_iter().try_for_each(|path| fs::remove_file(&path).ctx(&path))
}

#[cfg(test)]
mod tests {
    use super::super::cache::tests::{job, jobs};
    use super::super::test_fixtures::key;
    use super::*;
    use crate::testutil::{dir, touch};
    use rstest::rstest;
    use tempfile::TempDir;

    #[rstest]
    fn files_with_the_same_key_share_one_audio_file(dir: TempDir) {
        touch(&dir.path().join("k1.mp3"), b"");
        let mut same = job("2", "a");
        same.key = "k1".into();
        let selected = jobs(&[job("1", "a"), same, job("3", "b")]);
        assert_eq!(cached_audio(&selected, dir.path()).into_keys().collect::<Vec<_>>(), ["k1"]);
    }

    /// `--unused` removes only files with the name of a cache file.
    #[rstest]
    fn unused_files_have_the_name_of_a_cache_file(dir: TempDir) {
        let file = |key: &str| dir.path().join(format!("{key}.mp3"));
        touch(&file(&key('a')), b"used");
        touch(&file(&key('b')), b"unused");
        touch(&file("music"), b"");
        touch(&dir.path().join("notes.txt"), b"");
        fs::create_dir(file(&key('c'))).unwrap();
        let found = unused(dir.path(), &HashSet::from([key('a')])).unwrap();
        assert_eq!((found.files, found.bytes, found.paths), (1, 6, vec![file(&key('b'))]));
    }
}
