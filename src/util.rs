//! Small helpers for all modules: errors, logging, hashing, case-insensitive paths, JSON state, URLs.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use md5::{Digest, Md5};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

// -- errors -----------------------------------------------------------------------------------------

/// An error of mwpipe. `main` shows its text, without a backtrace.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A problem that the user can correct.
    #[error("{0}")]
    Message(String),
    /// An HTTP error from the Nexus API. The caller uses the status to decide if it must use a fallback.
    #[error("{message}")]
    Api { message: String, status: u16 },
    /// A failed file operation. The text starts with the path, so that the user knows which file failed.
    #[error("{}: {source}", path.display())]
    File { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Xml(#[from] roxmltree::Error),
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Error::Message(message.into())
    }

    pub fn api(message: impl Into<String>, status: u16) -> Self {
        Error::Api { message: message.into(), status }
    }

    /// The HTTP status of a Nexus API error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Api { status, .. } => Some(*status),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Return early with an `Error` made from a format string.
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => { return Err($crate::util::Error::new(format!($($arg)*))) };
}

/// Add the path to an I/O error, so that the message tells the user which file failed.
pub trait Context<T> {
    fn ctx(self, path: &Path) -> Result<T>;
}

impl<T> Context<T> for io::Result<T> {
    fn ctx(self, path: &Path) -> Result<T> {
        self.map_err(|source| Error::File { path: path.to_path_buf(), source })
    }
}

// -- logging ----------------------------------------------------------------------------------------

#[cfg(test)]
thread_local! {
    /// Set by tests: the log lines of this thread go here, and not to stderr.
    static CAPTURE: std::cell::RefCell<Option<Vec<(log::Level, String)>>> = const { std::cell::RefCell::new(None) };
}

/// Write the log lines of mwpipe as "I message" to stderr. `-v` adds the debug lines.
pub fn init_logging(verbose: bool) {
    // The logger lets each mwpipe line through; the max level of `log` selects the lines.
    let _ = env_logger::Builder::new()
        .filter_level(log::LevelFilter::Off)
        .filter_module("mwpipe", log::LevelFilter::Debug)
        .format(|buf, record| {
            let line = format!("{} {}", &record.level().as_str()[..1], record.args());
            #[cfg(test)]
            if capture(record.level(), &line) {
                return Ok(());
            }
            writeln!(buf, "{line}")
        })
        .try_init(); // Err: a logger is already set (a test or a second call)
    log::set_max_level(if verbose { log::LevelFilter::Debug } else { log::LevelFilter::Info });
}

/// Keep the line if this thread captures its log lines.
#[cfg(test)]
fn capture(level: log::Level, line: &str) -> bool {
    CAPTURE.with(|cap| cap.borrow_mut().as_mut().map(|lines| lines.push((level, line.to_string())))).is_some()
}

/// Run `f` and return its result with the log lines that it wrote on this thread (tests only).
#[cfg(test)]
pub fn capture_logs<R>(f: impl FnOnce() -> R) -> (R, Vec<(log::Level, String)>) {
    init_logging(true);
    CAPTURE.with(|cap| *cap.borrow_mut() = Some(Vec::new()));
    let result = f();
    let lines = CAPTURE.with(|cap| cap.borrow_mut().take()).unwrap_or_default();
    (result, lines)
}

// -- hashing ----------------------------------------------------------------------------------------

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn md5sum(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).ctx(path)?;
    let mut digest = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf).ctx(path)?;
        if n == 0 {
            break;
        }
        digest.update(&buf[..n]);
    }
    Ok(hex(&digest.finalize()))
}

// -- names and paths --------------------------------------------------------------------------------

/// Change a mod name to a portable directory name.
pub fn safe_name(text: &str, limit: usize) -> String {
    let mut cleaned = String::new();
    let mut in_bad_run = false;
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || " ._+-".contains(c) {
            cleaned.push(c);
            in_bad_run = false;
        } else if !in_bad_run {
            cleaned.push('_');
            in_bad_run = true;
        }
    }
    let cleaned = cleaned.trim_matches([' ', '.', '_']);
    let name = if cleaned.is_empty() { "mod" } else { cleaned };
    name.chars().take(limit).collect()
}

/// Normalise a path that is relative to the archive: forward slashes, no leading './' or '/'.
pub fn norm_rel(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.trim_matches('/');
    path.strip_prefix("./").unwrap_or(path).to_string()
}

/// The string form of a path, with the normalisation of Python's `pathlib`: no repeated or
/// trailing separators, no "." components.
pub fn path_str(path: &Path) -> String {
    let mut out = String::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push('/'),
            Component::CurDir => {}
            other => {
                if !out.is_empty() && !out.ends_with('/') {
                    out.push('/');
                }
                out.push_str(&other.as_os_str().to_string_lossy());
            }
        }
    }
    if out.is_empty() { ".".to_string() } else { out }
}

/// The file name of a path as a string ("" if there is none).
pub fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Split a path into (root, extension), as Python's `os.path.splitext` does.
/// The extension starts at the last '.' of the last component, unless that component starts with dots only.
pub fn split_ext(path: &str) -> (&str, &str) {
    let base_start = path.rfind('/').map_or(0, |i| i + 1);
    let base = &path[base_start..];
    match base.rfind('.') {
        Some(dot) if base[..dot].chars().any(|c| c != '.') => path.split_at(base_start + dot),
        _ => (path, ""),
    }
}

/// The extension of a file name, in lower case (".esp"), or "".
pub fn ext_lower(path: &Path) -> String {
    split_ext(&file_name(path)).1.to_lowercase()
}

/// An absolute path without "..", with each existing part resolved through its symlinks.
/// The parts that do not exist are kept as they are (like Python's non-strict `Path.resolve`).
pub fn resolve(path: &Path) -> PathBuf {
    let absolute =
        if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut out = PathBuf::new();
    let mut exists = true; // below a missing part, nothing can exist or be a symlink
    for comp in absolute.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => {
                out.push(name);
                if exists {
                    match fs::canonicalize(&out) {
                        Ok(real) => out = real,
                        Err(_) => exists = false,
                    }
                }
            }
        }
    }
    out
}

/// Return true if `path` is `base` or below it, after the code resolves '..' and symlinks.
pub fn is_inside(base: &Path, path: &Path) -> bool {
    resolve(path).starts_with(resolve(base))
}

/// Join a path from an untrusted file (FOMOD, collection.json) to `base`.
/// Return an error if the result is outside `base` (for example, '../x').
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    let target = base.join(norm_rel(rel));
    if !is_inside(base, &target) {
        bail!("The path leaves its directory: {rel:?}");
    }
    Ok(target)
}

/// Find `rel` below `base` and ignore the case (the authors make mod archives on Windows).
///
/// Return None if `rel` has a ".." component: the result must stay inside `base` (`rel` can come from an
/// untrusted collection.json or mod list).
pub fn resolve_ci(base: &Path, rel: &str) -> Option<PathBuf> {
    let rel = norm_rel(rel);
    if rel.split('/').any(|p| p == "..") {
        return None;
    }
    let mut current = base.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty() && *p != ".") {
        let exact = current.join(part);
        if exact.exists() {
            current = exact;
            continue;
        }
        if !current.is_dir() {
            return None;
        }
        let wanted = part.to_lowercase();
        current = sorted_dir(&current).into_iter().find(|c| file_name(c).to_lowercase() == wanted)?;
    }
    Some(current)
}

/// The entries of a directory, sorted by name. A directory that cannot be read gives no entries.
pub fn sorted_dir(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(read) => read.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    entries
}

/// Every entry below `root` that is not a directory (files and symlinks), sorted, without following
/// symlinks to directories (like `os.walk`).
pub fn walk_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut subdirs = Vec::new();
        for path in sorted_dir(&dir) {
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => subdirs.push(path),
                Ok(_) => files.push(path),
                Err(_) => {} // the extractor can rename a temporary file while we look
            }
        }
        stack.extend(subdirs.into_iter().rev());
    }
    files
}

/// Copy a directory tree into `dst`. Existing directories are merged and existing files are replaced.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst).ctx(dst)?;
    for entry in sorted_dir(src) {
        let target = dst.join(entry.file_name().unwrap_or_default());
        if entry.is_dir() {
            copy_tree(&entry, &target)?;
        } else {
            fs::copy(&entry, &target).ctx(&entry)?;
        }
    }
    Ok(())
}

/// Move a file or directory. If a rename is not possible (another filesystem), copy and delete.
pub fn move_path(src: &Path, dst: &Path) -> Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        copy_tree(src, dst)?;
        fs::remove_dir_all(src).ctx(src)
    } else {
        fs::copy(src, dst).ctx(src)?;
        fs::remove_file(src).ctx(src)
    }
}

/// Remove a directory tree. A tree that does not exist is not an error.
pub fn remove_tree(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err).ctx(path),
        _ => Ok(()),
    }
}

/// The full path of a program in PATH, as `shutil.which` finds it.
pub fn which(program: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let is_exe = |p: &Path| p.is_file() && fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    if program.contains('/') {
        let path = PathBuf::from(program);
        return is_exe(&path).then_some(path);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|p| is_exe(p))
}

// -- text -------------------------------------------------------------------------------------------

/// The characters that end a line for Python's `str.splitlines()`.
pub const LINE_BREAKS: &[char] =
    &['\n', '\r', '\u{0b}', '\u{0c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}'];

/// Split text into lines, as Python's `str.splitlines()` does ("\r\n" is one line break).
pub fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if LINE_BREAKS.contains(&c) {
            lines.push(&text[start..i]);
            let mut end = i + c.len_utf8();
            if c == '\r' && chars.peek().is_some_and(|&(_, next)| next == '\n') {
                chars.next();
                end += 1;
            }
            start = end;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// Decode Windows-1252 text (Morrowind.ini, plugin headers). Undefined bytes become U+FFFD.
pub fn decode_cp1252(bytes: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '€', '\u{fffd}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{fffd}', 'Ž', '\u{fffd}',
        '\u{fffd}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{fffd}', 'ž', 'Ÿ',
    ];
    bytes
        .iter()
        .map(|&b| match b {
            0x80..=0x9f => HIGH[(b - 0x80) as usize],
            _ => b as char,
        })
        .collect()
}

// -- JSON state -------------------------------------------------------------------------------------

/// Read a JSON file. Return None if the file does not exist.
pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| Error::new(format!("{}: invalid JSON: {err}", path.display()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).ctx(path),
    }
}

/// Read a JSON file. Return the default value if the file does not exist.
pub fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    Ok(load_json(path)?.unwrap_or_default())
}

/// Write a JSON file atomically, with sorted keys and an indent of 2.
pub fn save_json<T: Serialize + ?Sized>(path: &Path, data: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ctx(parent)?;
    }
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    // through Value: its objects sort their keys
    let value = serde_json::to_value(data)?;
    let text = serde_json::to_string_pretty(&value)?;
    fs::write(&tmp, text).ctx(&tmp)?;
    fs::rename(&tmp, path).ctx(path)
}

/// JSON text with the format of Python's `json.dumps(value, sort_keys=True)`.
/// The install manifest stores hashes of this text, so it must stay the same as in older versions.
pub fn py_json(value: &Value) -> String {
    let mut out = String::new();
    write_py_json(value, &mut out);
    out
}

fn write_py_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\u{08}' => out.push_str("\\b"),
                    '\u{0c}' => out.push_str("\\f"),
                    c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                        let mut units = [0u16; 2];
                        for unit in c.encode_utf16(&mut units) {
                            out.push_str(&format!("\\u{unit:04x}"));
                        }
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py_json(&Value::String(key.clone()), out);
                out.push_str(": ");
                write_py_json(&map[key], out);
            }
            out.push('}');
        }
    }
}

// -- URLs -------------------------------------------------------------------------------------------

/// The parts of a URL, as Python's `urllib.parse.urlsplit` gives them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UrlParts {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl UrlParts {
    pub fn split(url: &str) -> UrlParts {
        let mut parts = UrlParts::default();
        let mut rest = url;
        if let Some(colon) = url.find(':') {
            let scheme = &url[..colon];
            if colon > 0
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            {
                parts.scheme = scheme.to_lowercase();
                rest = &url[colon + 1..];
            }
        }
        if let Some(after) = rest.strip_prefix("//") {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            parts.netloc = after[..end].to_string();
            rest = &after[end..];
        }
        if let Some((before, fragment)) = rest.split_once('#') {
            parts.fragment = fragment.to_string();
            rest = before;
        }
        if let Some((before, query)) = rest.split_once('?') {
            parts.query = query.to_string();
            rest = before;
        }
        parts.path = rest.to_string();
        parts
    }

    /// The host name in lower case, without user information and port. "" if there is none.
    pub fn hostname(&self) -> String {
        let host = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        let host = if let Some(inner) = host.strip_prefix('[') {
            inner.split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
        host.to_lowercase()
    }

    pub fn join(&self) -> String {
        let mut url = String::new();
        if !self.scheme.is_empty() {
            url.push_str(&self.scheme);
            url.push(':');
        }
        if !self.netloc.is_empty() || self.scheme == "https" || self.scheme == "http" {
            url.push_str("//");
            url.push_str(&self.netloc);
        }
        url.push_str(&self.path);
        if !self.query.is_empty() {
            url.push('?');
            url.push_str(&self.query);
        }
        if !self.fragment.is_empty() {
            url.push('#');
            url.push_str(&self.fragment);
        }
        url
    }

    /// The first value of a query parameter (with '+' as a space and %-escapes decoded).
    pub fn query_param(&self, name: &str) -> Option<String> {
        self.query.split(['&', ';']).find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (unquote(&key.replace('+', " ")) == name).then(|| unquote(&value.replace('+', " ")))
        })
    }
}

/// Percent-encode `text` as Python's `urllib.parse.quote(text, safe)` does.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) || safe.as_bytes().contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Decode %-escapes (invalid UTF-8 becomes U+FFFD).
pub fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let digit = |b: u8| (b as char).to_digit(16);
            if let (Some(high), Some(low)) = (digit(bytes[i + 1]), digit(bytes[i + 2])) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use rstest::rstest;
    use serde_json::json;

    #[test]
    fn file_errors_keep_the_path_and_the_source() {
        let path = Path::new("/no/such/file");
        let err = fs::read(path).ctx(path).unwrap_err();
        assert!(err.to_string().starts_with("/no/such/file: "), "{err}");
        let source = std::error::Error::source(&err).and_then(|s| s.downcast_ref::<io::Error>());
        assert_eq!(source.map(io::Error::kind), Some(io::ErrorKind::NotFound));
        assert_eq!(Error::api("x", 404).status(), Some(404));
        assert_eq!(Error::new("x").status(), None);
    }

    #[test]
    fn safe_join_keeps_paths_inside() {
        let base = Path::new("/tmp/mwpipe-test-base");
        assert_eq!(safe_join(base, "/a\\b").unwrap(), base.join("a").join("b"));
    }

    #[rstest]
    #[case::parent("..")]
    #[case::up_and_back("a/../../outside")]
    #[case::windows("a\\..\\..\\outside")]
    fn resolve_ci_refuses_parent_components(#[case] rel: &str, dir: tempfile::TempDir) {
        fs::create_dir_all(dir.path().join("base/a")).unwrap();
        fs::create_dir_all(dir.path().join("outside")).unwrap();
        assert_eq!(resolve_ci(&dir.path().join("base"), rel), None);
    }

    #[rstest]
    fn safe_join_refuses_paths_outside(#[values("../x", "a/../../x", "..\\x")] bad: &str) {
        assert!(safe_join(Path::new("/tmp/mwpipe-test-base"), bad).is_err());
    }

    #[rstest]
    #[case::punctuation("Tamriel: Data / Rebirth!", "Tamriel_ Data _ Rebirth")]
    #[case::nothing_left("???", "mod")]
    fn safe_names(#[case] text: &str, #[case] expected: &str) {
        assert_eq!(safe_name(text, 80), expected);
    }

    #[rstest]
    #[case::double_dot("tr/lnd/c_01..dds", ("tr/lnd/c_01.", ".dds"))]
    #[case::hidden_file(".hidden", (".hidden", ""))]
    #[case::dot_in_folder("a.b/c", ("a.b/c", ""))]
    fn extensions(#[case] path: &str, #[case] expected: (&str, &str)) {
        assert_eq!(split_ext(path), expected);
    }

    #[test]
    fn normalized_paths() {
        assert_eq!(norm_rel("\\./x/"), "x");
        assert_eq!(path_str(Path::new("/a//b/./c/")), "/a/b/c");
    }

    #[test]
    fn python_json_format() {
        let value = json!({"md5": "x", "choices": null, "data": ["a", "é"], "hashes": [{"path": "a\\b"}]});
        assert_eq!(
            py_json(&value),
            r#"{"choices": null, "data": ["a", "\u00e9"], "hashes": [{"path": "a\\b"}], "md5": "x"}"#
        );
    }

    #[test]
    fn lines_like_python() {
        assert_eq!(split_lines("a\r\nb\rc\u{2028}d\n"), vec!["a", "b", "c", "d"]);
        assert_eq!(split_lines("a\n\nb"), vec!["a", "", "b"]);
    }

    #[test]
    fn url_parts() {
        let parts = UrlParts::split("nxm://Morrowind/mods/3/files/33?key=abc&file_id=4#x");
        assert_eq!((parts.scheme.as_str(), parts.hostname().as_str()), ("nxm", "morrowind"));
        assert_eq!((parts.path.as_str(), parts.fragment.as_str()), ("/mods/3/files/33", "x"));
        assert_eq!(parts.query_param("file_id").as_deref(), Some("4"));
        assert_eq!(UrlParts::split("https://user@Host.example:8443/p").hostname(), "host.example");
        assert_eq!(unquote("a%20b%2"), "a b%2");
    }
}
