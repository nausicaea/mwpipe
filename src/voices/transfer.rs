//! Move the generated voices to another computer: `voices export` writes the audio of the cache to a ZIP file,
//! and `voices import` puts it into the cache of the other computer. The voices step there finds the audio in
//! the cache and does not need a TTS service.
//!
//! The ZIP file has one `<cache key>.mp3` for each file of the last run (voices.json), and `voices.toml`. The
//! cache key is the hash of the model, the voice and the text (`cache::cache_key`). Thus the other computer
//! uses a file only if its plan has the same line with the same voice.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Seek, Write};
use std::path::Path;

use crate::bail;
use crate::util::{Context, Error, Result, load_json_or_default, write_atomic};

use super::cache::is_cache_name;
use super::output::FORGOTTEN;
use super::tts::{MAX_AUDIO, is_mp3};

/// The file name that means stdin or stdout.
pub const STDIO: &str = "-";
/// The name of `voices.toml` in the ZIP file.
pub const CONFIG_ENTRY: &str = "voices.toml";

/// The result of an import.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Imported {
    /// The files that were not in the cache.
    pub added: usize,
    /// The files that were in the cache.
    pub known: usize,
    /// The entries that are not voice files of mwpipe (a bad name, not MP3, too large).
    pub skipped: usize,
    /// The `voices.toml` of the computer that made the export.
    pub config: Option<String>,
}

/// The audio of the files of the last run, from the manifest of the voices step (target -> cache key).
#[derive(Debug, Default)]
pub struct ManifestKeys {
    /// The cache keys.
    pub keys: BTreeSet<String>,
    /// The number of files whose audio `voices forget` removed.
    pub forgotten: usize,
}

pub fn manifest_keys(manifest_file: &Path) -> Result<ManifestKeys> {
    let manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let forgotten = manifest.values().filter(|key| *key == FORGOTTEN).count();
    let keys = manifest.into_values().filter(|key| is_cache_name(&format!("{key}.mp3"))).collect();
    Ok(ManifestKeys { keys, forgotten })
}

/// Write the ZIP file to `out`: the audio of the files in the manifest, and `config` (voices.toml), if it
/// exists. Return the number of audio files. The files are MP3, thus they are stored without compression.
pub fn export<W: Write + Seek>(manifest_file: &Path, cache: &Path, config: &Path, out: W) -> Result<usize> {
    let ManifestKeys { keys, forgotten } = manifest_keys(manifest_file)?;
    let mut zip = zip::ZipWriter::new(out);
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(false);
    let zip_err = |err: zip::result::ZipError| Error::new(format!("voices export: {err}"));
    if config.is_file() {
        zip.start_file(CONFIG_ENTRY, options).map_err(zip_err)?;
        zip.write_all(&fs::read(config).ctx(config)?)?;
    }
    let mut count = 0;
    let mut missing = 0;
    for key in &keys {
        let path = cache.join(format!("{key}.mp3"));
        if !path.is_file() {
            missing += 1;
            continue;
        }
        zip.start_file(format!("{key}.mp3"), options).map_err(zip_err)?;
        io::copy(&mut fs::File::open(&path).ctx(&path)?, &mut zip).ctx(&path)?;
        count += 1;
    }
    zip.finish().map_err(zip_err)?;
    if missing > 0 {
        log::warn!("voices: {missing} files of the last run are not in the cache, thus they are not in the export");
    }
    if forgotten > 0 {
        log::warn!(
            "voices: {forgotten} files have no audio in the export, because 'voices forget' removed it. To make new audio, \
             run 'voices generate'"
        );
    }
    if count == 0 {
        bail!("No voice files to export. Run the voices step first.");
    }
    Ok(count)
}

/// Read the ZIP file `input` and put its voice files into `cache`. Read at most `limit` bytes of audio. With
/// `dry_run`, count the files, but do not write them.
pub fn import<R: Read + Seek>(input: R, cache: &Path, limit: u64, dry_run: bool) -> Result<Imported> {
    let zip_err = |err: zip::result::ZipError| Error::new(format!("voices import: {err}"));
    let mut zip = zip::ZipArchive::new(input).map_err(zip_err)?;
    if !dry_run {
        fs::create_dir_all(cache).ctx(cache)?;
    }
    let mut result = Imported::default();
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(zip_err)?;
        let name = entry.name().map_err(zip_err)?.to_string();
        if name == CONFIG_ENTRY {
            let mut text = String::new();
            entry.by_ref().take(1 << 20).read_to_string(&mut text)?;
            result.config = Some(text);
            continue;
        }
        if entry.is_dir() {
            continue;
        }
        // the names come from the ZIP file: use only the names of cache files, thus no path leaves the cache
        if !is_cache_name(&name) {
            log::warn!("voices: skipping {name:?}: it is not a voice file of mwpipe");
            result.skipped += 1;
            continue;
        }
        let target = cache.join(&name);
        if target.is_file() {
            result.known += 1;
            continue;
        }
        let mut audio = Vec::new();
        entry.by_ref().take(MAX_AUDIO + 1).read_to_end(&mut audio)?;
        if audio.len() as u64 > MAX_AUDIO || !is_mp3(&audio) {
            log::warn!("voices: skipping {name}: it is not MP3, or it is larger than {} MiB", MAX_AUDIO >> 20);
            result.skipped += 1;
            continue;
        }
        total += audio.len() as u64;
        if total > limit {
            bail!("The voice files in the import are larger than the limit (--extract-limit).");
        }
        if !dry_run {
            write_atomic(&target, &audio)?;
        }
        result.added += 1;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, names_in, touch, zip_bytes};
    use crate::voices::test_fixtures::key;
    use rstest::rstest;
    use std::io::Cursor;
    use tempfile::TempDir;

    #[rstest]
    #[case::key(&key('a'), true)]
    #[case::digits(&"0123456789".repeat(7)[..64], true)]
    #[case::upper(&key('A'), false)]
    #[case::short(&key('a')[1..], false)]
    #[case::not_hex(&key('g'), false)]
    #[case::path(&format!("../{}", &key('a')[3..]), false)]
    fn cache_names(#[case] stem: &str, #[case] expected: bool) {
        assert_eq!(is_cache_name(&format!("{stem}.mp3")), expected);
        assert!(!is_cache_name(stem));
    }

    /// A cache with the files `a` and `b`, a manifest that uses `a` twice, `b` and `c` (not in the cache), and a
    /// voices.toml. Return the ZIP file of the export.
    fn exported(dir: &Path) -> Vec<u8> {
        let cache = dir.join("cache");
        touch(&cache.join(format!("{}.mp3", key('a'))), b"ID3 a");
        touch(&cache.join(format!("{}.mp3", key('b'))), b"ID3 b");
        touch(&cache.join(format!("{}.mp3", key('d'))), b"ID3 d"); // not in the manifest
        let manifest = serde_json::json!({"x/1.mp3": key('a'), "x/2.mp3": key('a'), "y/1.mp3": key('b'),
                                          "y/2.mp3": key('c'), "z/1.mp3": "../bad"});
        touch(&dir.join("voices.json"), manifest.to_string().as_bytes());
        touch(&dir.join("voices.toml"), b"[tts]\n");
        let mut out = Cursor::new(Vec::new());
        let count = export(&dir.join("voices.json"), &cache, &dir.join("voices.toml"), &mut out).unwrap();
        assert_eq!(count, 2);
        out.into_inner()
    }

    #[rstest]
    fn export_then_import_fills_the_other_cache(dir: TempDir) {
        let zip = exported(dir.path());
        let other = dir.path().join("other");
        touch(&other.join(format!("{}.mp3", key('b'))), b"ID3 old");
        let imported = import(Cursor::new(&zip), &other, 1 << 20, false).unwrap();
        let expected = Imported { added: 1, known: 1, skipped: 0, config: Some("[tts]\n".into()) };
        assert_eq!(imported, expected);
        assert_eq!(fs::read(other.join(format!("{}.mp3", key('a')))).unwrap(), b"ID3 a");
        // a file in the cache stays as it is
        assert_eq!(fs::read(other.join(format!("{}.mp3", key('b')))).unwrap(), b"ID3 old");
        assert!(!other.join(format!("{}.mp3", key('d'))).exists());

        // a second import adds nothing
        let again = import(Cursor::new(&zip), &other, 1 << 20, false).unwrap();
        assert_eq!((again.added, again.known), (0, 2));
    }

    #[rstest]
    fn the_export_warns_about_forgotten_audio(dir: TempDir) {
        let manifest = dir.path().join("voices.json");
        crate::util::save_json(&manifest, &BTreeMap::from([("1.mp3", key('a').as_str()), ("2.mp3", FORGOTTEN)]))
            .unwrap();
        touch(&dir.path().join(format!("{}.mp3", key('a'))), b"ID3 a");
        let (count, logs) = crate::util::capture_logs(|| {
            export(&manifest, dir.path(), &dir.path().join("none.toml"), Cursor::new(Vec::new())).unwrap()
        });
        assert_eq!(count, 1);
        assert!(logs.len() == 1 && logs[0].1.contains("1 files have no audio in the export"), "{logs:?}");
    }

    #[rstest]
    fn dry_run_writes_nothing(dir: TempDir) {
        let zip = exported(dir.path());
        let other = dir.path().join("other");
        assert_eq!(import(Cursor::new(&zip), &other, 1 << 20, true).unwrap().added, 2);
        assert!(!other.exists());
    }

    #[rstest]
    fn export_needs_files(dir: TempDir) {
        let err = export(&dir.path().join("voices.json"), dir.path(), dir.path(), Cursor::new(Vec::new()));
        assert!(err.unwrap_err().to_string().contains("Run the voices step first"));
    }

    #[rstest]
    fn import_skips_unsafe_and_bad_entries(dir: TempDir) {
        let good = format!("{}.mp3", key('a'));
        let bad = format!("{}.mp3", key('b'));
        let nested = format!("x/{}.mp3", key('c'));
        let zip = zip_bytes(&[(&good, "ID3 a"), (&bad, "not audio"), (&nested, "ID3 c"), ("../evil.mp3", "ID3 e")]);
        let cache = dir.path().join("cache");
        let imported = import(Cursor::new(zip), &cache, 1 << 20, false).unwrap();
        assert_eq!((imported.added, imported.skipped, imported.config), (1, 3, None));
        assert_eq!(names_in(&cache), [good]);
        assert!(!dir.path().join("evil.mp3").exists());
    }

    #[rstest]
    fn import_keeps_the_size_limit(dir: TempDir) {
        let zip = exported(dir.path());
        let err = import(Cursor::new(&zip), &dir.path().join("other"), 6, false).unwrap_err();
        assert!(err.to_string().contains("--extract-limit"), "{err}");
    }

    #[rstest]
    fn import_rejects_a_file_that_is_not_zip(dir: TempDir) {
        assert!(import(Cursor::new(b"text".to_vec()), dir.path(), 1 << 20, false).is_err());
    }
}
