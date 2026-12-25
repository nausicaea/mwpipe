//! Helpers for the unit tests.

use std::cell::RefCell;
use std::fs;
use std::io::{Cursor, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rstest::fixture;
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::archives::DEFAULT_LIMIT;
use crate::bail;
use crate::nexus::{
    Body, CollectionArchive, CollectionData, CollectionInfo, CollectionRef, CreatedCollection, FileId, FileVersion,
    MainFile, ModFile, ModId, ModPage, Nexus, User,
};
use crate::pipeline::{Options, Pipeline};
use crate::settings::Settings;
use crate::tools::Runner;
use crate::util::{Reports, Result, file_name, file_stem, save_json};
use crate::voices::audio::Pcm;

/// The output of a `Reports` in a test.
#[derive(Clone, Default)]
pub struct Output(std::rc::Rc<RefCell<Vec<u8>>>);

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
}

impl Write for Output {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Reports (`json`: as `--json`) that write to a buffer, and the buffer.
pub fn reports(json: bool) -> (Reports, Output) {
    let out = Output::default();
    (Reports::new(json, Box::new(out.clone())), out)
}

/// Reports that write to nothing, for the tests that do not check the reports.
pub fn no_reports() -> Reports {
    Reports::new(false, Box::new(std::io::sink()))
}

/// Run `f` with reports to a buffer (`json`: as `--json`). Return its result and the output, with the JSON object
/// at the end.
pub fn capture_reports<R>(json: bool, f: impl FnOnce(&mut Reports) -> R) -> (R, String) {
    capture_detailed_reports(json, false, f)
}

/// As `capture_reports`, and with `modifications` (as `--show-modifications`) the reports also give each line
/// whose text a mod changed.
pub fn capture_detailed_reports<R>(json: bool, modifications: bool, f: impl FnOnce(&mut Reports) -> R) -> (R, String) {
    let out = Output::default();
    let mut reports = Reports::new(json, Box::new(out.clone())).with_modifications(modifications);
    let result = f(&mut reports);
    reports.finish();
    (result, out.text())
}

pub fn tmp() -> TempDir {
    tempfile::tempdir().expect("a temporary directory")
}

/// rstest fixture: a temporary directory for one test. It is deleted at the end of the test.
#[fixture]
pub fn dir() -> TempDir {
    tmp()
}

/// Write a file. Make the parent directories first.
pub fn touch(path: &Path, data: &[u8]) -> PathBuf {
    fs::create_dir_all(path.parent().expect("a parent")).unwrap();
    fs::write(path, data).unwrap();
    path.to_path_buf()
}

/// Write a program that everyone can start. Make the parent directories first.
pub fn executable(path: &Path, text: &str) -> PathBuf {
    touch(path, text.as_bytes());
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_path_buf()
}

pub fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) {
    fs::create_dir_all(path.parent().expect("a parent")).unwrap();
    save_json(path, value).unwrap();
}

/// Write `collection.json` and make it the current collection.
pub fn write_collection(s: &Settings, collection: &Value) {
    write_json(&s.state_dir.join("collections/c/collection.json"), collection);
    write_json(
        &s.state_dir.join("current.json"),
        &json!({"slug": "c", "game": "morrowind", "revision": 1, "name": "C", "dir": "collections/c"}),
    );
}

/// A zip archive in memory (the same bytes for the same files).
pub fn zip_bytes<D: AsRef<[u8]>>(files: &[(&str, D)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in files {
        zip.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(data.as_ref()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

pub fn make_zip<D: AsRef<[u8]>>(path: &Path, files: &[(&str, D)]) -> PathBuf {
    touch(path, &zip_bytes(files))
}

/// Run `f` without the rights of root, because root can write everything. A normal user has no change.
/// Only Linux can change the user of one thread. On other systems, the test of root fails.
pub fn without_root<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "linux")]
    // SAFETY: geteuid and setfsuid change no memory. setfsuid has an effect only on this thread.
    unsafe {
        if libc::geteuid() == 0 {
            const NOBODY: u32 = 65534;
            std::os::unix::fs::chown(dir, Some(NOBODY), None).unwrap();
            libc::setfsuid(NOBODY);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            libc::setfsuid(0);
            return result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = dir;
    f()
}

/// The names of the entries in a directory, sorted.
pub fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

/// Settings below `dir`. They do not use environment variables.
pub fn settings(dir: &Path) -> Settings {
    let data = dir.join("data");
    let morrowind = data.join("Morrowind");
    Settings {
        openmw_cfg: dir.join("cfg/openmw.cfg"),
        morrowind_data: morrowind.join("Data Files"),
        morrowind_ini: morrowind.join("Morrowind.ini"),
        mods_dir: data.join("ModData"),
        generated_dir: data.join("Generated"),
        cache_dir: dir.join("cache"),
        state_dir: dir.join("state"),
        config_dir: dir.join("config"),
        downloads_dir: dir.join("cache/downloads"),
        overrides_file: dir.join("config/overrides.json"),
        voice_preview_dir: dir.join("voice-preview"),
        data_dir: data,
        dry_run: false,
        extract_limit: DEFAULT_LIMIT,
    }
}

/// A pipeline on `settings(dir)`, with its directories made.
pub fn pipeline(dir: &Path, opts: Options) -> Pipeline {
    let s = settings(dir);
    s.ensure_dirs().unwrap();
    Pipeline::new(s, opts).unwrap()
}

/// A `Runner` that calls a closure and records each command.
pub struct FnRunner<F: Fn(&[String], &Path, &Path) -> Result<()>> {
    f: F,
    pub calls: RefCell<Vec<Vec<String>>>,
}

impl<F: Fn(&[String], &Path, &Path) -> Result<()>> FnRunner<F> {
    pub fn new(f: F) -> Self {
        FnRunner { f, calls: RefCell::new(Vec::new()) }
    }

    pub fn names(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| file_name(Path::new(&c[0]))).collect()
    }
}

impl FnRunner<fn(&[String], &Path, &Path) -> Result<()>> {
    /// A runner that only records the commands.
    pub fn quiet() -> Self {
        Self::new(|_, _, _| Ok(()))
    }
}

impl<F: Fn(&[String], &Path, &Path) -> Result<()>> Runner for FnRunner<F> {
    fn run(&self, cmd: &[String], cfg: &Path, cwd: &Path, _dry_run: bool) -> Result<()> {
        self.calls.borrow_mut().push(cmd.to_vec());
        (self.f)(cmd, cfg, cwd)
    }
}

/// The work of a fake plox: reverse the plugins of an openmw.cfg. The plugins `first` stay at the start.
pub fn reverse_plugins(cfg: &Path, first: &[&str]) {
    let text = fs::read_to_string(cfg).unwrap();
    let (content, rest): (Vec<&str>, Vec<&str>) = text.lines().partition(|l| l.starts_with("content="));
    let (first, others): (Vec<&str>, Vec<&str>) =
        content.into_iter().partition(|l| first.iter().any(|f| l["content=".len()..].eq_ignore_ascii_case(f)));
    let lines: Vec<&str> = rest.into_iter().chain(first).chain(others.into_iter().rev()).collect();
    fs::write(cfg, lines.join("\n") + "\n").unwrap();
}

/// The JSON of a request body, for a fake `Http`. None for a body that is not JSON.
pub fn json_body(body: &Body) -> Option<Value> {
    match body {
        Body::Bytes(bytes) => serde_json::from_slice(bytes).ok(),
        _ => None,
    }
}

/// Audio for the tests: a sine tone of 440 Hz.
pub fn tone(rate: u32, seconds: f32, amplitude: f32) -> Pcm {
    let count = (rate as f32 * seconds) as usize;
    let step = 2.0 * std::f32::consts::PI * 440.0 / rate as f32;
    Pcm { rate, samples: (0..count).map(|i| (i as f32 * step).sin() * amplitude).collect() }
}

pub type DownloadFn = Box<dyn Fn(&str, &Path)>;

/// No network: a client that answers lookups from tables and records what it would send.
#[derive(Default)]
pub struct FakeClient {
    /// ("upload", Some(file name), is_file) and ("create", collection id, collection data)
    pub sent: RefCell<Vec<(String, Option<String>, Value)>>,
    pub downloads: RefCell<Vec<String>>,
    /// Writes the archive. Without it, each archive is a zip with one plugin named after the URL.
    pub download_fn: RefCell<Option<DownloadFn>>,
    pub files: RefCell<Vec<ModFile>>,
}

/// The default archive of a download: one plugin.
pub fn plugin_zip(stem: &str) -> Vec<u8> {
    let name = format!("Data Files/{stem}.esp");
    zip_bytes(&[(name.as_str(), stem)])
}

impl Nexus for FakeClient {
    fn user(&self) -> Result<User> {
        Ok(User { name: Some("Tester".into()), user_id: Some(7.into()), is_premium: true })
    }

    fn collection_archive(&self, reference: &CollectionRef) -> Result<CollectionArchive> {
        Ok(CollectionArchive {
            url: "https://example.org/dl".into(),
            revision: reference.revision.unwrap_or(1),
            collection_name: "C".into(),
        })
    }

    fn collection_info(&self, reference: &CollectionRef) -> Result<CollectionInfo> {
        if reference.slug != "qheyjt" {
            bail!("Cannot find collection {} on Nexus: no such collection", reference.slug);
        }
        Ok(CollectionInfo {
            id: "77".into(),
            name: Some("Fetcher's Almanac".into()),
            slug: "qheyjt".into(),
            game: "morrowind".into(),
            revision: Some(reference.revision.unwrap_or(3)),
        })
    }

    fn collection_name(&self, _game: &str, _collection_id: &str) -> Option<String> {
        None // like a v3 API without a read endpoint
    }

    fn file_url(&self, _game: &str, mod_id: ModId, file_id: FileId) -> Result<String> {
        Ok(format!("https://cdn.example/{mod_id}-{file_id}.zip"))
    }

    fn mod_info(&self, _game: &str, mod_id: ModId) -> Result<ModPage> {
        Ok(ModPage {
            name: Some(format!("Mod {mod_id}")),
            version: Some("1.0".into()),
            author: Some("Someone".into()),
            adult_content: mod_id == ModId(2),
            main_file_version: (mod_id != ModId(4)).then(|| MainFile { game_scoped_id: Some(FileId(mod_id.0 * 10)) }),
        })
    }

    fn file_version(&self, _game: &str, file_id: FileId) -> Result<FileVersion> {
        let size = plugin_zip(&format!("{}-{file_id}", file_id.0 / 10)).len();
        Ok(FileVersion { version: Some(format!("v{file_id}")), size_in_bytes: Some(size as u64) })
    }

    fn mod_files(&self, _game: &str, _mod_id: ModId) -> Vec<ModFile> {
        self.files.borrow().clone()
    }

    fn upload_file(&self, path: &Path, filename: &str) -> Result<String> {
        self.sent.borrow_mut().push(("upload".into(), Some(filename.into()), json!(path.is_file())));
        Ok("11111111-1111-1111-1111-111111111111".into())
    }

    fn create_collection(
        &self,
        _upload_id: &str,
        collection_data: &CollectionData,
        collection_id: Option<&str>,
    ) -> Result<CreatedCollection> {
        let data = serde_json::to_value(collection_data).unwrap();
        self.sent.borrow_mut().push(("create".into(), collection_id.map(String::from), data));
        Ok(CreatedCollection {
            id: Some("42".into()),
            slug: Some("abc123".into()),
            revision_number: Some(1),
            revision_status: Some("draft".into()),
        })
    }

    fn download(&self, url: &str, dest: &Path, _md5: Option<&str>) -> Result<PathBuf> {
        self.downloads.borrow_mut().push(url.to_string());
        if let Some(f) = self.download_fn.borrow().as_ref() {
            f(url, dest);
        } else {
            let stem = file_stem(Path::new(url));
            touch(dest, &plugin_zip(&stem));
        }
        Ok(dest.to_path_buf())
    }
}

/// A TES3 header record with these masters.
pub fn tes3(masters: &[&str]) -> Vec<u8> {
    let mut subs = Vec::new();
    for m in masters {
        subs.extend(b"MAST");
        subs.extend(u32::try_from(m.len() + 1).unwrap().to_le_bytes());
        subs.extend(m.as_bytes());
        subs.push(0);
        subs.extend(b"DATA");
        subs.extend(8u32.to_le_bytes());
        subs.extend([0u8; 8]);
    }
    let mut out = b"TES3".to_vec();
    for word in [u32::try_from(subs.len()).unwrap(), 0, 0] {
        out.extend(word.to_le_bytes());
    }
    out.extend(subs);
    out
}

/// A record of a TES3 plugin, with its sub-records (tag, data).
pub fn record(tag: &[u8], subs: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (t, d) in subs {
        body.extend(*t);
        body.extend(u32::try_from(d.len()).unwrap().to_le_bytes());
        body.extend(*d);
    }
    let mut out = tag.to_vec();
    for word in [u32::try_from(body.len()).unwrap(), 0, 0] {
        out.extend(word.to_le_bytes());
    }
    out.extend(body);
    out
}
