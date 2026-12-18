//! The downloads cache: the mod archives in Settings.downloads_dir, with their MD5 values.
//!
//! The MD5 values are in Settings.cache_dir/md5-cache.json. A new run does not hash the same archives again.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::settings::Settings;
use crate::util::{Context, Result, ext_lower, file_name, load_json, md5sum, save_json, sorted_dir};

/// A file that `DownloadCache::dedupe` removed (or would remove), and the identical file that it kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate {
    pub removed: PathBuf,
    pub kept: PathBuf,
}

/// The MD5 cache: archive name -> (size, modification time, MD5).
type Md5Cache = BTreeMap<String, CachedMd5>;

/// An entry of the MD5 cache: the size and the modification time of the archive, and its MD5.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct CachedMd5 {
    size: u64,
    modified: SystemTime,
    md5: String,
}

/// Read the MD5 cache. A file that is not valid (for example, the format of an older version) gives an
/// empty cache: mwpipe calculates the MD5 values again.
fn load_md5_cache(path: &Path) -> Md5Cache {
    load_json(path)
        .unwrap_or_else(|err| {
            log::warn!("{err}. mwpipe calculates the MD5 values again.");
            None
        })
        .unwrap_or_default()
}

/// The archives in the downloads directory, found by MD5 or by file name.
pub struct DownloadCache {
    dir: PathBuf,
    md5_cache_file: PathBuf,
    dry_run: bool,
    md5_cache: Option<Md5Cache>,                  // loaded on first use
    md5_index: Option<BTreeMap<String, PathBuf>>, // md5 -> archive in dir, rebuilt lazily
}

impl DownloadCache {
    pub fn new(settings: &Settings) -> Self {
        DownloadCache {
            dir: settings.downloads_dir.clone(),
            md5_cache_file: settings.cache_dir.join("md5-cache.json"),
            dry_run: settings.dry_run,
            md5_cache: None,
            md5_index: None,
        }
    }

    /// The downloads directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The archives in the downloads directory, sorted, without unfinished downloads.
    pub fn files(&self) -> Vec<PathBuf> {
        sorted_dir(&self.dir).into_iter().filter(|f| f.is_file() && ext_lower(f) != ".part").collect()
    }

    /// Tell the cache that a file was added to the downloads directory.
    pub fn added(&mut self) {
        self.md5_index = None; // pick up the new file on the next lookup
    }

    /// MD5 with a (size, mtime) cache.
    // The cache file stores mtime as a float (the Python format). The same file gives the same float.
    pub fn md5(&mut self, path: &Path) -> Result<String> {
        let cache = match &mut self.md5_cache {
            Some(cache) => cache,
            None => self.md5_cache.insert(load_md5_cache(&self.md5_cache_file)),
        };
        let meta = fs::metadata(path).ctx(path)?;
        let modified = meta.modified().ctx(path)?;
        let name = file_name(path);
        if let Some(entry) = cache.get(&name)
            && entry.size == meta.len()
            && entry.modified == modified
        {
            return Ok(entry.md5.clone());
        }
        let digest = md5sum(path)?;
        cache.insert(name, CachedMd5 { size: meta.len(), modified, md5: digest.clone() });
        save_json(&self.md5_cache_file, cache)?;
        Ok(digest)
    }

    /// All files in the downloads directory, with the MD5 as key.
    pub fn by_md5(&mut self) -> Result<&BTreeMap<String, PathBuf>> {
        if self.md5_index.is_none() {
            let mut index = BTreeMap::new();
            for p in self.files() {
                index.insert(self.md5(&p)?, p);
            }
            self.md5_index = Some(index);
        }
        Ok(self.md5_index.get_or_insert_default())
    }

    /// Find an archive by MD5. If the MD5 is empty, find it by file name (case is ignored).
    pub fn find(&mut self, md5: &str, file_name_hint: &str) -> Result<Option<PathBuf>> {
        let md5 = md5.to_lowercase();
        if !md5.is_empty() {
            return Ok(self.by_md5()?.get(&md5).cloned());
        }
        let name = file_name_hint.to_lowercase();
        if name.is_empty() {
            return Ok(None);
        }
        Ok(self.by_md5()?.values().find(|p| file_name(p).to_lowercase() == name).cloned())
    }

    /// Remove identical archives from the downloads directory.
    ///
    /// Return the duplicates. The code keeps the shortest name. If you give `only`, the code compares
    /// only that file, and removes it if a twin exists. This method obeys --dry-run.
    pub fn dedupe(&mut self, only: Option<&Path>) -> Result<Vec<Duplicate>> {
        let mut by_size: IndexMap<u64, Vec<PathBuf>> = IndexMap::new();
        for f in self.files() {
            by_size.entry(fs::metadata(&f).ctx(&f)?.len()).or_default().push(f);
        }
        let shortest = |files: &mut dyn Iterator<Item = &PathBuf>| {
            files.min_by_key(|f| (file_name(f).len(), file_name(f))).cloned().expect("a group has files")
        };
        let mut merged = Vec::new();
        for files in by_size.values() {
            if files.len() < 2 || only.is_some_and(|o| !files.iter().any(|f| f == o)) {
                continue;
            }
            let mut by_md5: IndexMap<String, Vec<PathBuf>> = IndexMap::new();
            for f in files {
                by_md5.entry(self.md5(f)?).or_default().push(f.clone());
            }
            for group in by_md5.values() {
                if group.len() < 2 || only.is_some_and(|o| !group.iter().any(|f| f == o)) {
                    continue;
                }
                let (keep, drop) = if let Some(only) = only {
                    (shortest(&mut group.iter().filter(|f| *f != only)), vec![only.to_path_buf()])
                } else {
                    let keep = shortest(&mut group.iter());
                    let drop = group.iter().filter(|f| **f != keep).cloned().collect();
                    (keep, drop)
                };
                for f in drop {
                    let verb = if self.dry_run { "would remove " } else { "removing " };
                    log::info!("{verb}duplicate {} == {}", file_name(&f), file_name(&keep));
                    if !self.dry_run {
                        fs::remove_file(&f).ctx(&f)?;
                        self.md5_index = None; // the index can point at the removed file
                    }
                    merged.push(Duplicate { removed: f, kept: keep.clone() });
                }
            }
        }
        Ok(merged)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::Value;
    use tempfile::TempDir;

    use super::*;
    use crate::testutil::{dir, settings, touch};
    use crate::util::capture_logs;

    fn cache(dir: &Path) -> (DownloadCache, PathBuf) {
        let s = settings(dir);
        s.ensure_dirs().unwrap();
        (DownloadCache::new(&s), s.downloads_dir)
    }

    #[rstest]
    fn dedupe_downloads(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        touch(&d.join("Mod-1-0.7z"), b"same");
        touch(&d.join("5-50-Mod-1-0.7z"), b"same");
        touch(&d.join("other.7z"), b"different");
        let merged = capture_logs(|| cache.dedupe(None)).0.unwrap();
        let names: Vec<(String, String)> = merged.iter().map(|d| (file_name(&d.removed), file_name(&d.kept))).collect();
        assert_eq!(names, [("5-50-Mod-1-0.7z".to_string(), "Mod-1-0.7z".to_string())]);
        assert_eq!(crate::testutil::names_in(&d), ["Mod-1-0.7z", "other.7z"]);
    }

    #[rstest]
    fn dedupe_dry_run_keeps_everything(dir: TempDir) {
        let mut s = settings(dir.path());
        s.dry_run = true;
        s.ensure_dirs().unwrap();
        touch(&s.downloads_dir.join("a.7z"), b"same");
        touch(&s.downloads_dir.join("bb.7z"), b"same");
        capture_logs(|| DownloadCache::new(&s).dedupe(None)).0.unwrap();
        assert_eq!(fs::read_dir(&s.downloads_dir).unwrap().count(), 2);
    }

    #[rstest]
    fn fresh_download_identical_to_existing_is_merged(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        touch(&d.join("Mod-1.7z"), b"same");
        touch(&d.join("Mod-1-copy.7z"), b"same");
        let kept = capture_logs(|| cache.dedupe(Some(&d.join("Mod-1-copy.7z")))).0.unwrap();
        assert_eq!(kept.iter().map(|d| file_name(&d.kept)).collect::<Vec<_>>(), ["Mod-1.7z"]);
        assert!(!d.join("Mod-1-copy.7z").exists());
    }

    #[rstest]
    fn dedupe_keeps_the_shortest_of_three(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        for name in ["bb.7z", "a.7z", "ccc.7z"] {
            touch(&d.join(name), b"same");
        }
        let merged = capture_logs(|| cache.dedupe(None)).0.unwrap();
        assert_eq!(merged.iter().map(|d| file_name(&d.removed)).collect::<Vec<_>>(), ["bb.7z", "ccc.7z"]);
        assert_eq!(crate::testutil::names_in(&d), ["a.7z"]);
    }

    #[rstest]
    fn dedupe_of_one_file_keeps_other_duplicates(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        touch(&d.join("x.7z"), b"same");
        touch(&d.join("y.7z"), b"same");
        let new = touch(&d.join("new.7z"), b"diff"); // the same size, another MD5
        assert_eq!(capture_logs(|| cache.dedupe(Some(&new))).0.unwrap(), []);
        assert_eq!(crate::testutil::names_in(&d), ["new.7z", "x.7z", "y.7z"]);
    }

    /// Write `content` to the file and set its mtime to the given seconds after the epoch.
    fn write_at(path: &Path, content: &[u8], seconds: f64) {
        fs::write(path, content).unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(seconds);
        fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
    }

    #[rstest]
    #[case::same_size_and_mtime(b"xyz", 1_000_000_000.5, "abc")]
    #[case::other_mtime(b"xyz", 1_000_000_001.5, "xyz")]
    #[case::other_size(b"wxyz", 1_000_000_000.5, "wxyz")]
    fn md5_cache_uses_size_and_mtime(
        dir: TempDir,
        #[case] content: &[u8],
        #[case] seconds: f64,
        #[case] expected_content: &str,
    ) {
        let (mut cache, d) = cache(dir.path());
        let archive = d.join("a.7z");
        write_at(&archive, b"abc", 1_000_000_000.5);
        cache.md5(&archive).unwrap();
        write_at(&archive, content, seconds);
        let expected_file = touch(&dir.path().join("expected"), expected_content.as_bytes());
        assert_eq!(cache.md5(&archive).unwrap(), md5sum(&expected_file).unwrap());
    }

    #[rstest]
    fn added_files_are_found(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        assert_eq!(cache.find("", "a.7z").unwrap(), None);
        let archive = touch(&d.join("a.7z"), b"abc");
        cache.added();
        assert_eq!(cache.find("", "A.7Z").unwrap(), Some(archive));
    }

    #[rstest]
    fn md5_cache_stores_size_time_and_md5(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        let archive = d.join("a.7z");
        write_at(&archive, b"abc", 1_000_000_000.5);
        let md5 = cache.md5(&archive).unwrap();
        let stored: Value = serde_json::from_str(&fs::read_to_string(&cache.md5_cache_file).unwrap()).unwrap();
        let time = serde_json::json!({"secs_since_epoch": 1_000_000_000, "nanos_since_epoch": 500_000_000});
        assert_eq!(stored["a.7z"], serde_json::json!({"size": 3, "modified": time, "md5": md5}));
    }

    #[rstest]
    #[case::older_version(r#"{"a.7z": [3, 1000000000.5, "00000000000000000000000000000000"]}"#)]
    #[case::not_json("{")]
    fn md5_cache_that_is_not_valid_is_made_again(dir: TempDir, #[case] text: &str) {
        let (mut cache, d) = cache(dir.path());
        let archive = d.join("a.7z");
        write_at(&archive, b"abc", 1_000_000_000.5);
        touch(&cache.md5_cache_file, text.as_bytes());
        let (md5, logs) = capture_logs(|| cache.md5(&archive));
        assert_eq!(md5.unwrap(), md5sum(&archive).unwrap());
        assert!(
            logs.iter().any(|(level, m)| *level == log::Level::Warn && m.contains("calculates the MD5")),
            "{logs:?}"
        );
        let stored: Value = serde_json::from_str(&fs::read_to_string(&cache.md5_cache_file).unwrap()).unwrap();
        assert!(stored["a.7z"].is_object());
    }

    #[rstest]
    fn dedupe_downloads_updates_the_md5_index(dir: TempDir) {
        let (mut cache, d) = cache(dir.path());
        touch(&d.join("a.7z"), b"same");
        touch(&d.join("b-copy.7z"), b"same"); // the index keeps the last file of a hash: this one
        let md5 = cache.md5(&d.join("a.7z")).unwrap();
        assert_eq!(cache.by_md5().unwrap()[&md5], d.join("b-copy.7z"));
        capture_logs(|| cache.dedupe(None)).0.unwrap();
        assert_eq!(cache.by_md5().unwrap()[&md5], d.join("a.7z"));
    }

    #[rstest]
    #[case::by_md5("900150983CD24FB0D6963F7D28E17F72", "", Some("x.7z"))]
    #[case::by_name("", "X.7Z", Some("x.7z"))]
    #[case::md5_wins_over_name("00000000000000000000000000000000", "x.7z", None)]
    #[case::nothing("", "", None)]
    fn find_by_md5_or_name(dir: TempDir, #[case] md5: &str, #[case] name: &str, #[case] expected: Option<&str>) {
        let (mut cache, d) = cache(dir.path());
        touch(&d.join("x.7z"), b"abc");
        touch(&d.join("y.7z.part"), b"abc"); // an unfinished download is never found
        assert_eq!(cache.find(md5, name).unwrap(), expected.map(|n| d.join(n)));
    }
}
