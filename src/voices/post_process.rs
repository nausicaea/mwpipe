//! `voices post-process`: change the files that are in the cache as `audio::encode_line` changes the new files: set the
//! peak (ADR-0019), and on request remove the breaths (ADR-0025). This command does not use the TTS server.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::util::{Context, Result, file_name, sorted_dir, write_atomic};

use super::audio::{self, count_breaths, decode_line, encode_at_peak, needs_gain, remove_breaths};
use super::cache::is_cache_name;

/// The result of `post_process_cache`.
#[derive(Debug, Default)]
pub struct PostProcessed {
    /// The cache keys of the changed files (or, with `dry_run`, the files that need a change).
    pub changed: HashSet<String>,
    /// The number of files with breaths. With `without_breaths`, they are also in `changed`.
    pub with_breaths: usize,
    /// The number of files that need no change.
    pub kept: usize,
    /// The files that the command cannot decode or write: (file name, error). They stay as they are.
    pub failed: Vec<(String, String)>,
}

/// What `post_process_file` did with one file.
struct Outcome {
    changed: bool,
    had_breaths: bool,
}

/// Set the peak of one cache file, and with `without_breaths` remove its breaths, if the file needs it.
fn post_process_file(path: &Path, without_breaths: bool, dry_run: bool) -> Result<Outcome> {
    let mut pcm = decode_line(&fs::read(path).ctx(path)?)?;
    let had_breaths = if without_breaths { remove_breaths(&mut pcm) } else { count_breaths(&pcm) } > 0;
    let changed = (without_breaths && had_breaths) || needs_gain(audio::peak(&pcm.samples));
    if changed && !dry_run {
        write_atomic(path, &encode_at_peak(pcm)?)?;
    }
    Ok(Outcome { changed, had_breaths })
}

/// Change each file in `cache` that needs it (`post_process_file`), with one thread for each CPU. The other files stay
/// as they are, thus a second run changes nothing. `dry_run`: write nothing.
pub fn post_process_cache(cache: &Path, without_breaths: bool, dry_run: bool) -> Result<PostProcessed> {
    let files: Vec<PathBuf> = if cache.is_dir() {
        sorted_dir(cache).into_iter().filter(|path| is_cache_name(&file_name(path))).collect()
    } else {
        Vec::new()
    };
    let (next, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let result = Mutex::new(PostProcessed::default());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(files.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = file_name(path);
                    let outcome = post_process_file(path, without_breaths, dry_run);
                    let mut result = result.lock().unwrap();
                    match outcome {
                        Ok(Outcome { changed, had_breaths }) => {
                            result.with_breaths += usize::from(had_breaths);
                            if changed {
                                result.changed.insert(name.trim_end_matches(".mp3").to_string());
                            } else {
                                result.kept += 1;
                            }
                        }
                        Err(err) => result.failed.push((name, err.to_string())),
                    }
                    drop(result);
                    let count = done.fetch_add(1, Ordering::Relaxed) + 1;
                    if count % 1000 == 0 {
                        log::info!("voices: post-process: {count} of {} files", files.len());
                    }
                }
            });
        }
    });
    let mut result = result.into_inner().unwrap();
    result.failed.sort();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, tone, touch};
    use crate::voices::audio::tests::parts;
    use crate::voices::audio::{decode_mp3, encode_mp3, peak};
    use crate::voices::test_fixtures::key;
    use rstest::rstest;
    use tempfile::TempDir;

    /// An MP3 file of 0.5 s of a tone with the peak `amplitude`, as a TTS server sends it (no new gain).
    fn line(amplitude: f32) -> Vec<u8> {
        encode_mp3(&tone(24_000, 0.5, amplitude)).unwrap()
    }

    fn file_peak(path: &Path) -> f32 {
        peak(&decode_mp3(&fs::read(path).unwrap()).unwrap().samples)
    }

    /// A quiet and a loud file get the peak −1 dBFS. A file at the peak, a damaged file and other files stay.
    #[rstest]
    fn post_process_sets_the_peak(dir: TempDir, #[values(false, true)] dry_run: bool) {
        let cache = dir.path();
        let (quiet, loud, good, damaged) = (key('a'), key('b'), key('c'), key('d'));
        for (k, data) in [(&quiet, line(0.05)), (&loud, line(1.0)), (&good, line(0.891)), (&damaged, b"ID3".to_vec())] {
            touch(&cache.join(format!("{k}.mp3")), &data);
        }
        touch(&cache.join("other.mp3"), b"not a cache file");
        let before = fs::read(cache.join(format!("{good}.mp3"))).unwrap();
        let result = post_process_cache(cache, false, dry_run).unwrap();
        assert_eq!(result.changed, HashSet::from([quiet.clone(), loud.clone()]));
        assert_eq!(result.kept, 1);
        assert_eq!(result.failed.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>(), [format!("{damaged}.mp3")]);
        assert_eq!(fs::read(cache.join(format!("{good}.mp3"))).unwrap(), before);
        for k in [&quiet, &loud] {
            let peak = file_peak(&cache.join(format!("{k}.mp3")));
            assert_eq!(needs_gain(peak), dry_run, "{k}: {peak}");
        }
        assert!(!cache.join(format!("{quiet}.mp3.tmp")).exists());
        if !dry_run {
            // a second run changes nothing
            let again = post_process_cache(cache, false, false).unwrap();
            assert!(again.changed.is_empty() && again.kept == 3, "{again:?}");
        }
    }

    /// A file with the correct peak and a breath at the start becomes shorter, one time, only with `without_breaths`.
    #[rstest]
    fn post_process_removes_the_breaths_on_request(dir: TempDir) {
        let path = dir.path().join(format!("{}.mp3", key('a')));
        let source = parts(24_000, &[(0.2, 0.02), (0.4, 0.0), (1.0, 0.891)]);
        let old = encode_mp3(&source).unwrap();
        touch(&path, &old);
        let result = post_process_cache(dir.path(), false, false).unwrap();
        assert_eq!((result.changed.len(), result.with_breaths, result.kept), (0, 1, 1));
        assert_eq!(fs::read(&path).unwrap(), old);
        for (dry_run, changed) in [(true, 1), (false, 1), (false, 0)] {
            let result = post_process_cache(dir.path(), true, dry_run).unwrap();
            assert_eq!((result.changed.len(), result.with_breaths), (changed, changed), "dry_run {dry_run}");
        }
        let seconds = decode_mp3(&fs::read(&path).unwrap()).unwrap().seconds();
        assert!((1.0..1.3).contains(&seconds), "{seconds}");
    }

    #[rstest]
    fn no_cache_is_no_work(dir: TempDir) {
        let result = post_process_cache(&dir.path().join("voices"), true, false).unwrap();
        assert!(result.changed.is_empty() && result.kept == 0 && result.failed.is_empty());
    }
}
