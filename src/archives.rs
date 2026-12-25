//! Archive extraction for untrusted mod archives (.7z, .zip, .rar, ...).
//!
//! The code tries 7-Zip first and bsdtar (libarchive) second. Then it makes the tree safe:
//! it removes symlinks, sets the permissions, and rejects each entry that leaves the destination and each entry
//! that is not a folder or a usual file.
//!
//! An archive can unpack to much more than its own size (a "zip bomb"). The extracted size of one archive
//! has a limit (default 10 GiB, see `--extract-limit`). Two controls enforce it while the extractor runs:
//! RLIMIT_FSIZE stops a single file that is too large at once, and a watcher stops the extractor when the
//! total of all files is too large. The number of files and folders also has a limit (`MAX_ENTRIES`), because empty
//! files have no size. When the extractor is complete, the code sets the permissions and measures the tree again:
//! the watcher cannot see the files in a folder without read permission.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use crate::bail;
use crate::util::{Context, Error, Result, create_parent, is_inside, remove_tree, which};

pub const GIB: u64 = 1 << 30;
pub const DEFAULT_LIMIT: u64 = 10 * GIB; // the largest Morrowind texture packs unpack to a few GiB
/// The maximum number of files and folders of one archive or one FOMOD install. The largest Morrowind mods have less
/// than 100 000.
pub const MAX_ENTRIES: u64 = 1_000_000;
const POLL: Duration = Duration::from_millis(500);

/// The size of a tree: the bytes of its files (a symlink counts as its own size), and the number of files and folders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TreeSize {
    pub bytes: u64,
    pub entries: u64,
}

impl std::ops::AddAssign for TreeSize {
    fn add_assign(&mut self, other: TreeSize) {
        self.bytes = self.bytes.saturating_add(other.bytes);
        self.entries = self.entries.saturating_add(other.entries);
    }
}

/// The maximum size of a tree. A tree with exactly this size is permitted.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub bytes: u64,
    pub entries: u64,
}

impl Limits {
    /// `bytes` from the settings, and `MAX_ENTRIES`.
    pub fn new(bytes: u64) -> Limits {
        Limits { bytes, entries: MAX_ENTRIES }
    }

    /// Return an error if `size` is more than a limit. `what` is the archive or the installer.
    pub fn check(self, what: &str, size: TreeSize) -> Result<()> {
        if size.bytes > self.bytes {
            bail!(
                "{what}: the files are larger than the limit of {} GiB. If {what} is correct, increase the limit with \
                 --extract-limit or MWPIPE_EXTRACT_LIMIT.",
                gib(self.bytes)
            );
        }
        if size.entries > self.entries {
            bail!("{what}: there are more files and folders than the limit of {}.", self.entries);
        }
        Ok(())
    }
}

/// The size of the tree below `root`. Return an error if a folder or a file cannot be read.
pub fn tree_size(root: &Path) -> Result<TreeSize> {
    measure(root, Err)
}

/// The size of the tree that an extractor writes now. An extractor can rename or remove a file while the code looks.
/// Thus this function ignores what it cannot read.
fn growing_tree_size(root: &Path) -> Result<TreeSize> {
    measure(root, |_| Ok(()))
}

fn measure(root: &Path, on_error: impl Fn(Error) -> Result<()>) -> Result<TreeSize> {
    let mut size = TreeSize::default();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir).ctx(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                on_error(err)?;
                continue;
            }
        };
        for entry in entries {
            // `metadata` of an entry does not follow a symlink
            match entry.and_then(|e| Ok((e.metadata()?, e))).ctx(&dir) {
                Ok((meta, entry)) => {
                    size += TreeSize { bytes: if meta.is_dir() { 0 } else { meta.len() }, entries: 1 };
                    if meta.is_dir() {
                        stack.push(entry.path());
                    }
                }
                Err(err) => on_error(err)?,
            }
        }
    }
    Ok(size)
}

/// A size in GiB as a short number (0.5, 10).
#[allow(clippy::cast_precision_loss)] // only for display, with 6 decimals
pub fn gib(bytes: u64) -> String {
    let value = bytes as f64 / GIB as f64;
    let text = format!("{value:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Run an extractor. Return (exit code, stderr), or the error of `limits` if the tree in `dest` became too large.
fn run_limited(
    what: &str,
    cmd: &[String],
    dest: &Path,
    limits: Limits,
    poll: Duration,
) -> Result<Result<(i32, String)>> {
    // One byte more than the limit: a file that RLIMIT_FSIZE cut off is larger than the limit, and its extractor can
    // still exit with 0.
    let max_file = limits.bytes.saturating_add(1);
    let mut err_file = tempfile::tempfile()?; // a pipe can fill and block
    let mut command = Command::new(&cmd[0]);
    command.args(&cmd[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(err_file.try_clone()?);
    // SAFETY: the closure runs in the child before exec and calls only async-signal-safe functions.
    unsafe {
        command.pre_exec(move || {
            let mut current = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            if libc::getrlimit(libc::RLIMIT_FSIZE, &raw mut current) != 0 {
                return Err(io::Error::last_os_error());
            }
            let cap = if current.rlim_max == libc::RLIM_INFINITY { max_file } else { max_file.min(current.rlim_max) };
            let new = libc::rlimit { rlim_cur: cap as libc::rlim_t, rlim_max: current.rlim_max };
            if libc::setrlimit(libc::RLIMIT_FSIZE, &raw const new) != 0 {
                return Err(io::Error::last_os_error());
            }
            libc::signal(libc::SIGXFSZ, libc::SIG_DFL); // stop the extractor, do not only fail the write
            Ok(())
        });
    }
    let mut child = command.spawn().map_err(|err| Error::new(format!("{}: {err}", cmd[0])))?;
    let step = Duration::from_millis(10).min(poll);
    let mut waited = Duration::ZERO;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        std::thread::sleep(step);
        waited += step;
        if waited >= poll {
            waited = Duration::ZERO;
            if let Err(err) = limits.check(what, growing_tree_size(dest)?) {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(Err(err));
            }
        }
    };
    let mut size = growing_tree_size(dest)?;
    if status.signal() == Some(libc::SIGXFSZ) {
        size.bytes = size.bytes.max(max_file); // the file can be in a folder without read permission
    }
    if let Err(err) = limits.check(what, size) {
        return Ok(Err(err));
    }
    let mut stderr = Vec::new();
    err_file.rewind()?;
    err_file.read_to_end(&mut stderr)?;
    let code = status.code().unwrap_or_else(|| -status.signal().unwrap_or(1));
    Ok(Ok((code, String::from_utf8_lossy(&stderr).into_owned())))
}

static SEVEN_ZIP_OK: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);

/// Return true if a `7z` banner is the banner of p7zip.
pub(crate) fn is_p7zip(banner: &str) -> bool {
    banner.to_lowercase().contains("p7zip")
}

/// Return false for p7zip. p7zip is not maintained, and it can write through a symlink from the archive.
///
/// The Docker image has the official 7-Zip, which is safe. p7zip is possible when mwpipe runs outside Docker.
fn seven_zip_is_safe(binary: &Path) -> bool {
    let mut cache = SEVEN_ZIP_OK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let cache = cache.get_or_insert_with(HashMap::new);
    *cache.entry(binary.to_path_buf()).or_insert_with(|| {
        // If mwpipe cannot identify the binary, it does not use it.
        let banner = Command::new(binary)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_or_else(|_| "p7zip".to_string(), |out| String::from_utf8_lossy(&out.stdout).into_owned());
        let safe = !is_p7zip(&banner);
        if !safe {
            log::warn!(
                "not using {}: it is p7zip, which is not safe for untrusted archives. \
                 mwpipe uses bsdtar. Install 7-Zip 21 or later, or run mwpipe in Docker.",
                binary.display()
            );
        }
        safe
    })
}

/// The names of 7-Zip, in the order to use them. `7zz` is the official build (the Docker image, Homebrew); it can
/// also extract RAR. `7z` is the name in many Linux packages, and also the name of p7zip.
const SEVEN_ZIP_NAMES: [&str; 2] = ["7zz", "7z"];

/// The first 7-Zip that `find` finds and that is `safe`.
fn find_seven_zip(find: impl Fn(&str) -> Option<PathBuf>, safe: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    SEVEN_ZIP_NAMES.iter().filter_map(|name| find(name)).find(|path| safe(path))
}

/// The 7-Zip in PATH that mwpipe uses, or None.
pub fn seven_zip() -> Option<PathBuf> {
    find_seven_zip(which, seven_zip_is_safe)
}

/// The extractor commands that are installed and safe, in the order to try them.
fn system_extractors(archive: &Path, dest: &Path) -> Vec<Vec<String>> {
    let (archive, dest) = (archive.display().to_string(), dest.display().to_string());
    let mut commands = Vec::new();
    if let Some(seven) = seven_zip() {
        commands.push(vec![
            seven.display().to_string(),
            "x".into(),
            "-y".into(),
            "-bso0".into(),
            "-bsp0".into(),
            format!("-o{dest}"),
            "--".into(),
            archive.clone(),
        ]);
    }
    if let Some(bsdtar) = which("bsdtar") {
        commands.push(vec![bsdtar.display().to_string(), "-x".into(), "-f".into(), archive, "-C".into(), dest]);
    }
    commands
}

/// Extract `archive` into a new `dest` directory and return `dest`.
///
/// Try 7-Zip, then bsdtar, then the built-in zip support. Make the tree safe after each success.
/// Return an error if no extractor can read the archive, an entry leaves `dest`, or the
/// extracted files are larger than `limit` bytes or are more than `MAX_ENTRIES`. The code removes `dest` after an
/// error about the size or about an entry that is not safe.
pub fn extract(archive: &Path, dest: &Path, limit: u64) -> Result<PathBuf> {
    extract_with(archive, dest, Limits::new(limit), &system_extractors(archive, dest), POLL)
}

pub(crate) fn extract_with(
    archive: &Path,
    dest: &Path,
    limits: Limits,
    commands: &[Vec<String>],
    poll: Duration,
) -> Result<PathBuf> {
    remove_tree(dest)?;
    fs::create_dir_all(dest).ctx(dest)?;
    let what = crate::util::file_name(archive);
    let mut errors = Vec::new();
    for cmd in commands {
        let (code, stderr) = match run_limited(&what, cmd, dest, limits, poll)? {
            Ok(result) => result,
            Err(err) => {
                remove_tree(dest)?;
                return Err(err); // another extractor would make the same files: do not try it
            }
        };
        if code == 0 {
            return accept(&what, dest, limits);
        }
        let stderr = stderr.trim();
        let tail: String = stderr.chars().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
        let name = crate::util::file_name(Path::new(&cmd[0]));
        errors.push(format!("{name}: {tail}"));
        remove_tree(dest)?;
        fs::create_dir_all(dest).ctx(dest)?;
    }
    if let Some(zip) = open_zip(archive) {
        extract_zip(zip, archive, dest, limits)?; // last resort: the built-in zip support
        return accept(&what, dest, limits);
    }
    if errors.is_empty() {
        errors.push("no extractor available".to_string());
    }
    bail!("Cannot extract {what}:\n  {}", errors.join("\n  "))
}

/// Make the new tree in `dest` safe and measure it. Remove it after an error.
fn accept(what: &str, dest: &Path, limits: Limits) -> Result<PathBuf> {
    let result = sanitise(dest).and_then(|()| limits.check(what, tree_size(dest)?));
    if let Err(err) = result {
        if let Err(remove) = remove_tree(dest) {
            log::warn!("cannot remove the extracted files: {remove}");
        }
        return Err(err);
    }
    Ok(dest.to_path_buf())
}

fn open_zip(archive: &Path) -> Option<zip::ZipArchive<fs::File>> {
    zip::ZipArchive::new(fs::File::open(archive).ok()?).ok()
}

fn extract_zip(mut zip: zip::ZipArchive<fs::File>, archive: &Path, dest: &Path, limits: Limits) -> Result<()> {
    let bad = |err: zip::result::ZipError| Error::new(format!("{}: {err}", archive.display()));
    let what = crate::util::file_name(archive);
    let mut size = TreeSize::default();
    let mut names = Vec::new();
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(bad)?;
        size.bytes = size.bytes.saturating_add(entry.size());
        names.push(entry.name().map_err(bad)?.to_string());
    }
    // The reader never gives more than the size in the header of an entry, so the headers are enough.
    // A name can make many folders: count each folder one time.
    let mut entries = HashSet::new();
    for name in &names {
        for path in Path::new(name).ancestors().filter(|p| !p.as_os_str().is_empty()) {
            if !entries.insert(path) {
                break; // the folders above it are also known
            }
        }
        size.entries = entries.len() as u64;
        limits.check(&what, size)?;
    }
    // The fallback writes only files and folders (no symlinks), so a name without ".." and root stays inside.
    for name in &names {
        if Path::new(name).components().any(|c| !matches!(c, Component::Normal(_) | Component::CurDir)) {
            bail!("{what}: entry leaves the extraction directory: {name}");
        }
    }
    for (i, name) in names.iter().enumerate() {
        let target = dest.join(name);
        if name.ends_with('/') {
            fs::create_dir_all(&target).ctx(&target)?;
            continue;
        }
        create_parent(&target)?;
        let mut entry = zip.by_index(i).map_err(bad)?;
        let size = entry.size();
        let mut out = fs::File::create(&target).ctx(&target)?;
        io::copy(&mut (&mut entry).take(size), &mut out).ctx(&target)?;
    }
    Ok(())
}

/// Make an extracted tree safe.
///
/// Remove each symlink. Set the permissions of files to 0644 and of directories to 0755, also of `root`: an archive
/// can have an entry for its top folder.
/// Return an error if a directory cannot be read, if an entry resolves to a path outside `root`, or if an entry is not
/// a directory or a usual file with one name. A hard link can be a second name of a file outside `root`, and a program
/// that opens a named pipe waits.
fn sanitise(root: &Path) -> Result<()> {
    if !fs::symlink_metadata(root).ctx(root)?.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).ctx(&dir)?; // before the code reads it
        let entries = fs::read_dir(&dir).and_then(Iterator::collect::<io::Result<Vec<_>>>).ctx(&dir)?;
        for path in entries.into_iter().map(|e| e.path()) {
            let meta = fs::symlink_metadata(&path).ctx(&path)?;
            if meta.file_type().is_symlink() {
                log::warn!("removing symlink from the archive: {}", path.strip_prefix(root).unwrap_or(&path).display());
                fs::remove_file(&path).ctx(&path)?;
                continue;
            }
            if !is_inside(root, &path) {
                bail!("Archive entry leaves the extraction directory: {}", path.display());
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() && meta.nlink() == 1 {
                fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).ctx(&path)?;
            } else {
                let kind = if meta.is_file() { "a hard link" } else { "a special file" };
                bail!("Archive entry is {kind}, which mwpipe does not permit: {}", path.display());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, make_zip, names_in, strings, without_root};
    use rstest::rstest;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    #[rstest]
    #[case::official_first(&["7zz", "7z"], &[], Some("7zz"))]
    #[case::only_7z(&["7z"], &[], Some("7z"))]
    #[case::unsafe_7z(&["7z"], &["7z"], None)]
    #[case::unsafe_7zz_then_7z(&["7zz", "7z"], &["7zz"], Some("7z"))]
    #[case::none(&[], &[], None)]
    fn seven_zip_prefers_7zz(#[case] installed: &[&str], #[case] unsafe_: &[&str], #[case] expected: Option<&str>) {
        let found = find_seven_zip(
            |name| installed.contains(&name).then(|| PathBuf::from(name)),
            |path| !unsafe_.iter().any(|u| path == Path::new(u)),
        );
        assert_eq!(found, expected.map(PathBuf::from));
    }

    const LIMIT: u64 = 1 << 20; // 1 MiB keeps the tests fast
    const LIMITS: Limits = Limits { bytes: LIMIT, entries: 500 };

    #[rstest]
    fn symlinks_are_removed_and_never_followed(dir: TempDir) {
        let root = dir.path().join("x");
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, "secret").unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(root.join("ok.txt"), "ok").unwrap();
        symlink(&outside, root.join("link")).unwrap();
        symlink(dir.path(), root.join("dirlink")).unwrap();
        let (result, logs) = crate::util::capture_logs(|| sanitise(&root));
        result.unwrap();
        assert!(logs.iter().any(|(level, _)| *level == log::Level::Warn));
        assert!(fs::symlink_metadata(root.join("link")).is_err());
        assert!(fs::symlink_metadata(root.join("dirlink")).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "secret");
        assert!(root.join("ok.txt").exists());
    }

    #[rstest]
    fn permissions_are_normalised(dir: TempDir) {
        let f = dir.path().join("d/f.esp");
        fs::create_dir(dir.path().join("d")).unwrap();
        fs::write(&f, "x").unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o777)).unwrap();
        sanitise(dir.path()).unwrap();
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(fs::metadata(dir.path().join("d")).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[rstest]
    fn zip_fallback_extracts_files(dir: TempDir) {
        let archive = make_zip(&dir.path().join("a.zip"), &[("Data Files/a.esp", "x")]);
        let dest = extract_with(&archive, &dir.path().join("out"), LIMITS, &[], POLL).unwrap();
        assert_eq!(fs::read_to_string(dest.join("Data Files/a.esp")).unwrap(), "x");
    }

    #[rstest]
    #[case::parent("../escaped.txt")]
    #[case::folder_then_parent("a/../../escaped.txt")]
    #[case::absolute("DIR/escaped.txt")]
    fn zip_entry_that_leaves_the_directory_is_rejected(dir: TempDir, #[case] name: &str) {
        let name = name.replace("DIR", &dir.path().display().to_string());
        let archive = make_zip(&dir.path().join("evil.zip"), &[(name.as_str(), "x")]);
        let err = extract_with(&archive, &dir.path().join("out"), LIMITS, &[], POLL).unwrap_err();
        assert!(err.to_string().contains("leaves the extraction directory"), "{err}");
        assert!(!dir.path().join("escaped.txt").exists());
    }

    #[rstest]
    fn unknown_format_without_extractor_is_an_error(dir: TempDir) {
        let archive = dir.path().join("a.7z");
        fs::write(&archive, "not an archive").unwrap();
        let err = extract_with(&archive, &dir.path().join("out"), LIMITS, &[], POLL).unwrap_err();
        assert!(err.to_string().contains("no extractor available"), "{err}");
    }

    #[rstest]
    #[case::p7zip("7-Zip [64] 16.02 : Copyright (c) 1999-2016 Igor Pavlov\np7zip Version 16.02 (locale=C)", true)]
    #[case::official("7-Zip (z) 24.09 (x64) : Copyright (c) 1999-2024 Igor Pavlov : 2024-11-29", false)]
    fn p7zip_banner_is_detected(#[case] banner: &str, #[case] expected: bool) {
        assert_eq!(is_p7zip(banner), expected);
    }

    #[rstest]
    fn p7zip_is_not_used_and_7zip_is_used(dir: TempDir) {
        let program = |name: &str, banner: &str| {
            crate::testutil::executable(&dir.path().join(name), &format!("#!/bin/sh\necho '{banner}'\n"))
        };
        let old = program("p7zip", "p7zip Version 16.02 (locale=C.UTF-8,Utf16=on)");
        let new = program("7zip", "7-Zip (z) 24.09 (x64) : Copyright (c) 1999-2024 Igor Pavlov : 2024-11-29");
        let (safe, logs) = crate::util::capture_logs(|| seven_zip_is_safe(&old));
        assert!(!safe);
        assert!(logs.iter().any(|(level, line)| *level == log::Level::Warn && line.contains("p7zip")));
        assert!(seven_zip_is_safe(&new));
        assert!(!seven_zip_is_safe(&dir.path().join("missing"))); // cannot identify it: do not use it
    }

    fn run(dest: &Path, script: &str, poll: Duration) -> Result<(i32, String)> {
        let cmd: Vec<String> = ["sh", "-c", script, "sh", &dest.display().to_string()].map(String::from).to_vec();
        run_limited("a.7z", &cmd, dest, LIMITS, poll).unwrap()
    }

    #[rstest]
    fn small_extraction_passes_and_errors_are_returned(dir: TempDir) {
        assert_eq!(run(dir.path(), r#"head -c 1000 /dev/zero > "$1/a"; echo warn >&2"#, POLL).unwrap().0, 0);
        let (code, stderr) = run(dir.path(), "echo broken archive >&2; exit 2", POLL).unwrap();
        assert_eq!((code, stderr.trim()), (2, "broken archive"));
    }

    #[rstest]
    fn one_file_larger_than_the_limit_stops_the_extractor(dir: TempDir) {
        assert!(run(dir.path(), r#"exec head -c 3145728 /dev/zero > "$1/big""#, POLL).is_err());
        assert!(fs::metadata(dir.path().join("big")).unwrap().len() <= LIMIT + 1);
    }

    #[rstest]
    fn cut_file_is_found_when_the_extractor_continues(dir: TempDir) {
        assert!(run(dir.path(), r#"head -c 3145728 /dev/zero > "$1/big"; exit 0"#, POLL).is_err());
    }

    #[rstest]
    fn many_files_larger_than_the_limit_stop_the_extractor(dir: TempDir) {
        let script =
            r#"i=0; while [ $i -lt 400 ]; do head -c 65536 /dev/zero > "$1/f$i"; i=$((i + 1)); sleep 0.01; done"#;
        assert!(run(dir.path(), script, Duration::from_millis(50)).is_err());
        assert!(fs::read_dir(dir.path()).unwrap().count() < 400);
    }

    #[rstest]
    fn extract_removes_the_files_and_reports_the_limit(dir: TempDir) {
        let dest = dir.path().join("out");
        let cmd: Vec<String> =
            ["sh", "-c", r#"head -c 3145728 /dev/zero > "$1/big""#, "sh", &dest.display().to_string()]
                .map(String::from)
                .to_vec();
        let never = vec!["false".to_string()]; // a second extractor must not run
        let err = extract_with(&dir.path().join("a.7z"), &dest, LIMITS, &[cmd, never], POLL).unwrap_err();
        assert!(err.to_string().contains("--extract-limit"), "{err}");
        assert!(!dest.exists());
    }

    #[rstest]
    fn zip_fallback_checks_the_sizes_in_the_headers(dir: TempDir) {
        let archive = dir.path().join("bomb.zip");
        let zeros = "\0".repeat(2 * usize::try_from(LIMIT).unwrap());
        make_zip(&archive, &[("zeros.bin", zeros.as_str())]);
        assert!(fs::metadata(&archive).unwrap().len() < LIMIT);
        let dest = dir.path().join("out");
        assert!(extract_with(&archive, &dest, LIMITS, &[], POLL).is_err());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[rstest]
    #[case::at_the_limit(100, true)]
    #[case::over_the_limit(99, false)]
    fn zip_fallback_permits_the_limit(dir: TempDir, #[case] limit: u64, #[case] extracted: bool) {
        let archive = dir.path().join("a.zip");
        make_zip(&archive, &[("a.bin", "x".repeat(60).as_str()), ("b.bin", "y".repeat(40).as_str())]);
        let dest = dir.path().join("out");
        assert_eq!(extract_with(&archive, &dest, Limits { bytes: limit, entries: 2 }, &[], POLL).is_ok(), extracted);
    }

    #[rstest]
    #[case::whole(10 * GIB, "10")]
    #[case::half(GIB / 2, "0.5")]
    fn gib_is_short(#[case] bytes: u64, #[case] expected: &str) {
        assert_eq!(gib(bytes), expected);
    }

    #[rstest]
    fn a_symlink_of_the_extractor_is_removed(dir: TempDir) {
        let secret = crate::testutil::touch(&dir.path().join("secret"), b"secret");
        let dest = dir.path().join("out");
        let script = r#"echo x > "$1/a.esp"; ln -s "$2" "$1/link""#;
        let cmd = strings(&["sh", "-c", script, "sh", &dest.display().to_string(), &secret.display().to_string()]);
        let (result, _) =
            crate::util::capture_logs(|| extract_with(&dir.path().join("a.7z"), &dest, LIMITS, &[cmd], POLL));
        result.unwrap();
        assert_eq!(names_in(&dest), ["a.esp"]);
    }

    #[rstest]
    fn the_second_extractor_starts_with_an_empty_folder(dir: TempDir) {
        let dest = dir.path().join("out");
        let sh = |script: &str| strings(&["sh", "-c", script, "sh", &dest.display().to_string()]);
        let commands = [sh(r#"echo x > "$1/part"; exit 2"#), sh(r#"echo x > "$1/a.esp""#)];
        extract_with(&dir.path().join("a.7z"), &dest, LIMITS, &commands, POLL).unwrap();
        assert_eq!(names_in(&dest), ["a.esp"]);
    }

    #[rstest]
    fn the_errors_of_all_extractors_are_reported(dir: TempDir) {
        let archive = crate::testutil::touch(&dir.path().join("a.7z"), b"not an archive");
        let commands = ["first", "second"].map(|text| strings(&["sh", "-c", &format!("echo {text} >&2; exit 2")]));
        let err = extract_with(&archive, &dir.path().join("out"), LIMITS, &commands, POLL).unwrap_err();
        assert_eq!(err.to_string(), "Cannot extract a.7z:\n  sh: first\n  sh: second");
    }

    #[rstest]
    fn zip_fallback_makes_no_symlinks(dir: TempDir) {
        let secret = crate::testutil::touch(&dir.path().join("secret"), b"secret");
        let mut zip = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        zip.add_symlink("link", secret.display().to_string(), options).unwrap();
        zip.add_directory("folder", options).unwrap();
        let archive = crate::testutil::touch(&dir.path().join("a.zip"), &zip.finish().unwrap().into_inner());
        let dest = extract_with(&archive, &dir.path().join("out"), LIMITS, &[], POLL).unwrap();
        assert_eq!(names_in(&dest), ["folder", "link"]);
        assert!(fs::symlink_metadata(dest.join("link")).unwrap().is_file());
        assert!(dest.join("folder").is_dir());
    }

    /// The header of an entry can give a size that is smaller than its data.
    #[rstest]
    fn zip_fallback_writes_at_most_the_size_in_the_header(dir: TempDir) {
        let size = 2 * u32::try_from(LIMIT).unwrap();
        let mut bytes = crate::testutil::zip_bytes(&[("zeros.bin", "\0".repeat(size as usize).as_str())]);
        let positions: Vec<usize> =
            bytes.windows(4).enumerate().filter(|(_, w)| *w == size.to_le_bytes()).map(|(i, _)| i).collect();
        assert_eq!(positions.len(), 2, "the local header and the central directory");
        for i in positions {
            bytes[i..i + 4].copy_from_slice(&100u32.to_le_bytes());
        }
        let archive = crate::testutil::touch(&dir.path().join("a.zip"), &bytes);
        let dest = dir.path().join("out");
        let _ = extract_with(&archive, &dest, LIMITS, &[], POLL); // an error is also correct
        let size = tree_size(&dest).unwrap();
        assert!(size.bytes <= 100, "{size:?}");
    }

    /// An archive can have an entry for its top folder.
    #[rstest]
    fn folders_without_permissions_are_examined(dir: TempDir, #[values("", "sub")] closed: &str) {
        without_root(dir.path(), || {
            let root = dir.path().join("out");
            fs::create_dir_all(root.join("sub")).unwrap();
            symlink("/etc/passwd", root.join("sub/link")).unwrap();
            fs::write(root.join("sub/a.esp"), "x").unwrap();
            let closed = root.join(closed);
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
            let err = tree_size(&root).unwrap_err(); // not an empty tree
            assert!(err.to_string().contains("ermission denied"), "{err}");
            crate::util::capture_logs(|| sanitise(&root)).0.unwrap();
            assert_eq!(fs::metadata(&closed).unwrap().permissions().mode() & 0o777, 0o755);
            assert_eq!(names_in(&root.join("sub")), ["a.esp"]);
            assert_eq!(tree_size(&root).unwrap(), TreeSize { bytes: 1, entries: 2 });
        });
    }

    /// The watcher does not see the files in a closed folder: the check after the extractor finds them.
    #[rstest]
    fn files_in_a_closed_folder_count_against_the_limit(dir: TempDir) {
        without_root(dir.path(), || {
            let dest = dir.path().join("out");
            fs::create_dir_all(dest.join("sub")).unwrap();
            for name in ["a", "b"] {
                fs::write(dest.join("sub").join(name), vec![0; LIMIT as usize]).unwrap();
            }
            fs::set_permissions(dest.join("sub"), fs::Permissions::from_mode(0o000)).unwrap();
            assert_eq!(growing_tree_size(&dest).unwrap().bytes, 0);
            let err = accept("a.7z", &dest, LIMITS).unwrap_err();
            assert!(err.to_string().contains("--extract-limit"), "{err}");
            assert!(!dest.exists());
        });
    }

    #[rstest]
    #[case::named_pipe(r#"mkfifo "$1/entry""#, "a special file")]
    #[case::hard_link_outside(r#"ln "$2" "$1/entry""#, "a hard link")]
    #[case::hard_link_inside(r#"echo x > "$1/a"; ln "$1/a" "$1/entry""#, "a hard link")]
    fn an_entry_that_is_not_a_usual_file_is_an_error(dir: TempDir, #[case] script: &str, #[case] message: &str) {
        let outside = crate::testutil::executable(&dir.path().join("outside"), "x");
        let mode = fs::metadata(&outside).unwrap().permissions().mode();
        let dest = dir.path().join("out");
        let cmd = strings(&["sh", "-c", script, "sh", &dest.display().to_string(), &outside.display().to_string()]);
        let err = extract_with(&dir.path().join("a.7z"), &dest, LIMITS, &[cmd], POLL).unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
        assert!(!dest.exists());
        assert_eq!(fs::metadata(&outside).unwrap().permissions().mode(), mode); // not changed through the link
    }

    #[rstest]
    #[case::when_it_is_complete("", POLL)]
    #[case::while_it_runs("; exec sleep 60", Duration::from_millis(20))]
    fn too_many_empty_files_stop_the_extraction(dir: TempDir, #[case] then: &str, #[case] poll: Duration) {
        let dest = dir.path().join("out");
        let script = format!(r#"cd "$1"; i=0; while [ $i -lt 501 ]; do : > f$i; i=$((i + 1)); done{then}"#);
        let cmd = strings(&["sh", "-c", &script, "sh", &dest.display().to_string()]);
        let err = extract_with(&dir.path().join("a.7z"), &dest, LIMITS, &[cmd], poll).unwrap_err();
        assert!(err.to_string().contains("more files and folders than the limit of 500"), "{err}");
        assert!(!dest.exists());
    }

    #[rstest]
    #[case::at_the_limit(&["a/b/1", "a/b/2"], true)]
    #[case::files(&["1", "2", "3", "4", "5"], false)]
    #[case::folders_in_one_name(&["a/b/c/d/e"], false)]
    fn zip_fallback_counts_files_and_folders(dir: TempDir, #[case] names: &[&str], #[case] extracted: bool) {
        let files: Vec<(&str, &str)> = names.iter().map(|name| (*name, "")).collect();
        let archive = make_zip(&dir.path().join("a.zip"), &files);
        let dest = dir.path().join("out");
        let result = extract_with(&archive, &dest, Limits { bytes: LIMIT, entries: 4 }, &[], POLL);
        assert_eq!(result.is_ok(), extracted, "{result:?}");
        assert!(extracted || names_in(&dest).is_empty(), "the check is before the first file");
    }
}
