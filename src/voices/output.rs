//! The output directory: the files of the cache in one data directory for each source, and their manifest.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::bail;
use crate::util::{Context, Result, create_parent, file_name, load_json_or_default, safe_join, save_json, sorted_dir};

use super::Dir;
use super::cache::{Job, cached};

/// Remove the empty directories below `dir` (not `dir`). Do not follow symlinks.
fn remove_empty_dirs(dir: &Path) {
    for child in sorted_dir(dir) {
        if fs::symlink_metadata(&child).is_ok_and(|m| m.is_dir()) {
            remove_empty_dirs(&child);
            let _ = fs::remove_dir(&child); // fails if the directory is not empty
        }
    }
}

/// The path of the voice files below the output directory of a source.
const AIV: [&str; 3] = ["Sound", "Vo", "AIV"];

/// The cache key in the manifest of an installed file whose audio `voices forget` removed from the cache.
pub const FORGOTTEN: &str = "";

/// The end of the name of the output directory of a source (`Morrowind.esm.voices`). The plugin name alone is not
/// a good name: plox and gocoverify take a data= directory with the extension of a plugin for a plugin.
const DIR_SUFFIX: &str = ".voices";

/// The output directory of a source below `root`, or None if `source` is not one plain file name. The name comes
/// from a plugin file: the directory must stay below `root`.
pub fn source_dir(root: &Path, source: &str) -> Option<PathBuf> {
    let plain = !source.is_empty() && source != "." && source != ".." && !source.contains(['/', '\\']);
    plain.then(|| root.join(format!("{source}{DIR_SUFFIX}")))
}

/// The data directories of the voices step below `root`, sorted: one for each source that has files. Up to
/// mwpipe 1.8, `root` itself had the files (`root/Sound`): then `root` is the first entry.
pub fn output_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for child in sorted_dir(root).into_iter().filter(|c| c.is_dir()) {
        let name = file_name(&child);
        if name.eq_ignore_ascii_case(AIV[0]) {
            dirs.insert(0, root.to_path_buf());
        } else if name.ends_with(DIR_SUFFIX) {
            dirs.push(child);
        }
    }
    dirs
}

/// Up to mwpipe 1.11, the output directory of a source had the name of the source (`Morrowind.esm`). Give these
/// directories the name of `source_dir`. The manifest records the sources, thus it stays the same.
pub fn rename_old_dirs(root: &Path) -> Result<()> {
    for child in sorted_dir(root).into_iter().filter(|c| c.is_dir()) {
        let name = file_name(&child);
        if name.eq_ignore_ascii_case(AIV[0]) || name.ends_with(DIR_SUFFIX) || !child.join(AIV[0]).is_dir() {
            continue;
        }
        let Some(new) = source_dir(root, &name) else { continue };
        if new.exists() {
            log::warn!("voices: not moving {} to {}: the directory exists", child.display(), new.display());
            continue;
        }
        log::info!("voices: moving {} to {}", child.display(), new.display());
        fs::rename(&child, &new).ctx(&new)?;
    }
    Ok(())
}

/// The file of a manifest entry `<source>/Sound/Vo/AIV/<directory>/<info id>.mp3`: see `target_path`. Up to mwpipe
/// 1.8, the entries had no source and were below `root/Sound/Vo/AIV`.
fn manifest_file_path(root: &Path, rel: &str) -> Result<PathBuf> {
    let parts: Vec<&str> = rel.splitn(5, '/').collect();
    match parts.as_slice() {
        [source, sound, vo, aiv, rest]
            if [*sound, *vo, *aiv].iter().zip(AIV).all(|(a, b)| a.eq_ignore_ascii_case(b)) =>
        {
            target_path(root, source, &[rest.trim_end_matches(".mp3").to_string()])
        }
        _ => safe_join(&root.join(AIV.join("/")), rel),
    }
}

/// The file of a job below `root`: `<source>.voices/Sound/Vo/AIV/<directory>/<info id>.mp3`.
fn target_path(root: &Path, source: &str, path: &[String]) -> Result<PathBuf> {
    match source_dir(root, source) {
        Some(dir) => safe_join(&dir.join(AIV.join("/")), &format!("{}.mp3", path.join("/"))),
        None => bail!("The source is not one file name: {source:?}"),
    }
}

/// The name of the file of a job in the manifest: `<source>/Sound/Vo/AIV/<directory>/<info id>.mp3`.
fn manifest_name(job: &Job) -> String {
    format!("{}/{}/{}.mp3", job.source, AIV.join("/"), job.path.join("/"))
}

/// The result of `apply`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The files of the jobs below the output directory.
    pub placed: usize,
    /// The other files of the manifest, which stay (`only_jobs`).
    pub others: usize,
    /// The files of the jobs that keep their old audio: `voices forget` removed it, and there is no new audio.
    pub kept: usize,
    /// The removed files of the last run.
    pub removed: usize,
}

/// Put the cached files into one data directory for each source below `root`
/// (`<root>/<source>.voices/Sound/Vo/AIV/...`). Remove the files of the last run that are not used now. The manifest
/// (file below `root` -> cache key) records the files of the step. A file with the key `FORGOTTEN` stays until the cache
/// has audio for it.
///
/// `only_jobs`: `jobs` are the files of a filter. Do not change the other files of the manifest.
pub fn apply(
    jobs: &IndexMap<Dir, Job>,
    cache: &Path,
    root: &Path,
    manifest_file: &Path,
    only_jobs: bool,
) -> Result<Applied> {
    rename_old_dirs(root)?;
    let old: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut new = BTreeMap::new();
    let mut result = Applied::default();
    if only_jobs {
        let selected: HashSet<String> = jobs.values().map(manifest_name).collect();
        new.extend(old.iter().filter(|(rel, _)| !selected.contains(*rel)).map(|(rel, key)| (rel.clone(), key.clone())));
        result.others = new.len();
    }
    for (path, job) in jobs {
        let source = cached(cache, job);
        let rel = manifest_name(job);
        if !source.is_file() {
            let forgotten = old.get(&rel).is_some_and(|key| key == FORGOTTEN);
            if forgotten && target_path(root, &job.source, path).is_ok_and(|target| target.is_file()) {
                new.insert(rel, FORGOTTEN.to_string());
                result.kept += 1;
            }
            continue;
        }
        // the IDs and the plugin names come from plugins: keep the file inside its directory
        let target = match target_path(root, &job.source, path) {
            Ok(target) => target,
            Err(err) => {
                log::warn!("voices: skipping {rel}: {err}");
                continue;
            }
        };
        if old.get(&rel) != Some(&job.key) || !target.is_file() {
            create_parent(&target)?;
            fs::copy(&source, &target).ctx(&target)?;
        }
        new.insert(rel, job.key.clone());
        result.placed += 1;
    }
    for rel in old.keys().filter(|rel| !new.contains_key(*rel)) {
        if manifest_file_path(root, rel).is_ok_and(|target| fs::remove_file(target).is_ok()) {
            result.removed += 1;
        }
    }
    remove_empty_dirs(root);
    save_json(manifest_file, &new)?;
    Ok(result)
}

/// The number of files that are not in `selected` but use the audio `keys`: the other files of the plan (`all`), and
/// the installed files.
pub fn shared_files(
    all: &IndexMap<Dir, Job>,
    selected: &IndexMap<Dir, Job>,
    manifest_file: &Path,
    keys: &HashSet<&str>,
) -> Result<usize> {
    let manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let selected: HashSet<String> = selected.values().map(manifest_name).collect();
    let planned = all.values().filter(|job| keys.contains(job.key.as_str())).map(manifest_name);
    let installed = manifest.into_iter().filter(|(_, key)| keys.contains(key.as_str())).map(|(rel, _)| rel);
    Ok(planned.chain(installed).filter(|rel| !selected.contains(rel)).collect::<HashSet<_>>().len())
}

/// Mark the installed files that use the audio `keys`, now or in the plan (`all`), as `FORGOTTEN`. Return their number.
pub fn mark_forgotten(all: &IndexMap<Dir, Job>, manifest_file: &Path, keys: &HashSet<&str>) -> Result<usize> {
    let mut manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let planned: HashSet<String> =
        all.values().filter(|job| keys.contains(job.key.as_str())).map(manifest_name).collect();
    let mut marked = 0;
    for (rel, key) in &mut manifest {
        if keys.contains(key.as_str()) || planned.contains(rel) {
            *key = FORGOTTEN.to_string();
            marked += 1;
        }
    }
    if marked > 0 {
        save_json(manifest_file, &manifest)?;
    }
    Ok(marked)
}

/// Remove the installed files of the jobs, and their entries in the manifest. Return the number of removed files.
pub fn uninstall(jobs: &IndexMap<Dir, Job>, root: &Path, manifest_file: &Path) -> Result<usize> {
    rename_old_dirs(root)?;
    let mut manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut removed = 0;
    for rel in jobs.values().map(manifest_name) {
        // the manifest keeps the entry of a file that stays
        if !manifest.contains_key(&rel) {
            continue;
        }
        let target = manifest_file_path(root, &rel)?;
        if target.is_file() {
            fs::remove_file(&target).ctx(&target)?;
            removed += 1;
        }
        manifest.remove(&rel);
    }
    remove_empty_dirs(root);
    save_json(manifest_file, &manifest)?;
    Ok(removed)
}

/// Copy the cache files with the keys `keys` again to their files in the manifest. `apply` copies a file only
/// when its key changes, thus a changed cache file needs this. Return the number of copied files.
pub fn copy_again(cache: &Path, root: &Path, manifest_file: &Path, keys: &HashSet<String>) -> Result<usize> {
    let manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut copied = 0;
    for (rel, key) in manifest.iter().filter(|(_, key)| keys.contains(*key)) {
        let (Ok(target), source) = (manifest_file_path(root, rel), cache.join(format!("{key}.mp3"))) else { continue };
        if target.is_file() && source.is_file() {
            fs::copy(&source, &target).ctx(&target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, touch};
    use crate::voices::cache::tests::{job, jobs};
    use rstest::rstest;
    use tempfile::TempDir;

    fn placed(placed: usize, removed: usize) -> Applied {
        Applied { placed, removed, ..Applied::default() }
    }

    #[rstest]
    fn apply_copies_and_removes_old_files(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        let (a, b) = (job("1", "a"), job("2", "b"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&cache.join("k2.mp3"), b"b");
        let mut same = job("4", "a"); // the same text as `a`: one cache file for two files
        same.key = a.key.clone();
        let missing = job("5", "e"); // no file in the cache
        assert_eq!(apply(&jobs(&[a.clone(), b, same, missing]), &cache, &out, &manifest, false).unwrap(), placed(3, 0));
        let base = out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m");
        assert!(base.join("1.mp3").is_file() && base.join("2.mp3").is_file());
        let mut escape = job("3", "c");
        escape.path = vec!["..".into(), "..".into(), "..".into(), "x".into()];
        touch(&cache.join("k3.mp3"), b"c");
        let (counts, _) =
            crate::util::capture_logs(|| apply(&jobs(&[a, escape]), &cache, &out, &manifest, false).unwrap());
        assert_eq!(counts, placed(1, 2));
        assert!(!base.join("2.mp3").exists() && !base.join("4.mp3").exists() && !dir.path().join("x.mp3").exists());
        assert_eq!(apply(&jobs(&[]), &cache, &out, &manifest, false).unwrap(), placed(0, 1));
        assert!(!out.join("Mod.esp.voices").exists());
    }

    #[rstest]
    #[case::plugin("Bloodmoon.esm", true)]
    #[case::parent("..", false)]
    #[case::here(".", false)]
    #[case::empty("", false)]
    #[case::slash("a/b.esp", false)]
    #[case::backslash("a\\b.esp", false)]
    fn a_source_is_one_plain_name(dir: TempDir, #[case] source: &str, #[case] placed: bool) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        let mut one = job("1", "a");
        one.source = source.into();
        touch(&cache.join("k1.mp3"), b"a");
        let (counts, _) = crate::util::capture_logs(|| apply(&jobs(&[one]), &cache, &out, &manifest, false).unwrap());
        assert_eq!(counts, Applied { placed: usize::from(placed), ..Applied::default() });
        let files = crate::util::walk_files(dir.path());
        assert_eq!(files.iter().filter(|f| f.ends_with("1.mp3")).count(), usize::from(placed), "{files:?}");
    }

    #[rstest]
    fn copy_again_copies_only_the_given_keys(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("m.json"));
        touch(&cache.join("k1.mp3"), b"new");
        touch(&cache.join("k2.mp3"), b"new");
        let base = out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m");
        touch(&base.join("1.mp3"), b"old");
        touch(&base.join("2.mp3"), b"old");
        let entries = r#"{"Mod.esp/Sound/Vo/AIV/nord/m/1.mp3": "k1", "Mod.esp/Sound/Vo/AIV/nord/m/2.mp3": "k2",
            "Mod.esp/Sound/Vo/AIV/nord/m/3.mp3": "k1", "../../x.mp3": "k1"}"#;
        touch(&manifest, entries.as_bytes());
        let keys = HashSet::from(["k1".to_string()]);
        assert_eq!(copy_again(&cache, &out, &manifest, &keys).unwrap(), 1);
        assert_eq!(fs::read(base.join("1.mp3")).unwrap(), b"new");
        assert_eq!(fs::read(base.join("2.mp3")).unwrap(), b"old");
        assert!(!base.join("3.mp3").exists() && !dir.path().join("x.mp3").exists());
    }

    /// A run with a filter changes only the files of the filter: the files of other lines stay, also with a different
    /// key or without audio in the cache.
    #[rstest]
    fn apply_with_a_filter_keeps_the_other_files(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("m.json"));
        for key in ["k1", "k2", "k3"] {
            touch(&cache.join(format!("{key}.mp3")), key.as_bytes());
        }
        apply(&jobs(&[job("1", "a"), job("2", "b"), job("3", "c")]), &cache, &out, &manifest, false).unwrap();
        fs::remove_file(cache.join("k2.mp3")).unwrap();
        // the filter has the lines 3 (it has no audio now) and 4
        let mut changed = job("3", "new");
        changed.key = "k9".into();
        touch(&cache.join("k4.mp3"), b"k4");
        let result = apply(&jobs(&[changed, job("4", "d")]), &cache, &out, &manifest, true).unwrap();
        assert_eq!(result, Applied { placed: 1, others: 2, kept: 0, removed: 1 });
        assert_eq!(
            crate::testutil::names_in(&out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m")),
            ["1.mp3", "2.mp3", "4.mp3"]
        );
        let saved: BTreeMap<String, String> = load_json_or_default(&manifest).unwrap();
        assert_eq!(saved.values().collect::<Vec<_>>(), ["k1", "k2", "k4"]);
    }

    /// Up to mwpipe 1.11, the directory of a source had the name of the plugin. The manifest stays the same.
    #[rstest]
    fn apply_renames_the_old_directories_of_the_sources(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&out.join("Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"), b"a");
        touch(&manifest, br#"{"Mod.esp/Sound/Vo/AIV/nord/m/1.mp3": "k1"}"#);
        assert!(output_dirs(&out).is_empty());
        assert_eq!(apply(&jobs(&[job("1", "a")]), &cache, &out, &manifest, false).unwrap(), placed(1, 0));
        assert!(!out.join("Mod.esp").exists());
        assert_eq!(output_dirs(&out), [out.join("Mod.esp.voices")]);
        let saved: BTreeMap<String, String> = load_json_or_default(&manifest).unwrap();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"]);
    }

    /// Up to mwpipe 1.8, the files were below `<root>/Sound/Vo/AIV`, and the manifest had no source.
    #[rstest]
    fn apply_moves_the_files_of_the_old_layout(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&out.join("Sound/Vo/AIV/nord/m/1.mp3"), b"a");
        touch(&manifest, br#"{"nord/m/1.mp3": "k1"}"#);
        assert_eq!(output_dirs(&out), std::slice::from_ref(&out));
        assert_eq!(apply(&jobs(&[job("1", "a")]), &cache, &out, &manifest, false).unwrap(), placed(1, 1));
        assert!(!out.join("Sound").exists() && out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m/1.mp3").is_file());
        assert_eq!(output_dirs(&out), [out.join("Mod.esp.voices")]);
        let saved: BTreeMap<String, String> = load_json_or_default(&manifest).unwrap();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"]);
    }
}
