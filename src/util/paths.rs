//! Names and paths: portable names, extensions, and paths that must stay inside their folder.

use std::fs;
use std::path::{Component, Path, PathBuf};

use super::{Result, sorted_dir};
use crate::bail;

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

/// The key of a path in the game (a BSA entry, a model or a sound): forward slashes, lower case.
pub fn game_path(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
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

/// Return true if `path` is `base` or below it, after the code resolves '..' and symlinks.
///
/// Both paths must exist (see `fs::canonicalize`). A path that does not exist is not inside.
pub fn is_inside(base: &Path, path: &Path) -> bool {
    match (fs::canonicalize(base), fs::canonicalize(path)) {
        (Ok(base), Ok(path)) => path.starts_with(base),
        _ => false,
    }
}

/// Join a path from an untrusted file (FOMOD, collection.json) to `base`.
///
/// The code removes each ".." with the part before it, so that the result has no "..". Return an error if a
/// ".." goes above `base`, or if the deepest part of the result that exists is outside `base` (for example,
/// a symlink in `base` that points out, or a dangling symlink).
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    let rel_norm = norm_rel(rel);
    let mut parts = Vec::new();
    for part in rel_norm.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    bail!("The path leaves its directory: {rel:?}");
                }
            }
            _ => parts.push(part),
        }
    }
    let target = parts.iter().fold(base.to_path_buf(), |path, part| path.join(part));
    if fs::symlink_metadata(base).is_ok() {
        // Below `base`, only the parts that exist can be symlinks.
        let existing = target.ancestors().find(|p| fs::symlink_metadata(p).is_ok());
        if !existing.is_some_and(|p| is_inside(base, p)) {
            bail!("The path leaves its directory: {rel:?}");
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use rstest::rstest;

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
    #[case::new_file("new/x", true)]
    #[case::existing_folder("folder/x", true)]
    #[case::symlink_out("link/x", false)]
    #[case::missing_then_symlink("missing/../link/x", false)]
    #[case::parent_inside("folder/../new", true)]
    #[case::dangling_symlink("dangling", false)]
    fn safe_join_checks_symlinks(#[case] rel: &str, #[case] ok: bool, dir: tempfile::TempDir) {
        let base = dir.path().join("base");
        fs::create_dir_all(base.join("folder")).unwrap();
        fs::create_dir_all(dir.path().join("outside")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside"), base.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("outside/none"), base.join("dangling")).unwrap();
        let joined = safe_join(&base, rel);
        assert_eq!(joined.is_ok(), ok, "{rel}");
        assert!(!joined.is_ok_and(|p| p.components().any(|c| c == Component::ParentDir)));
    }

    #[rstest]
    fn is_inside_resolves_symlinks_and_needs_existing_paths(dir: tempfile::TempDir) {
        let base = dir.path().join("base");
        fs::create_dir_all(base.join("a")).unwrap();
        std::os::unix::fs::symlink(dir.path(), base.join("up")).unwrap();
        assert!(is_inside(&base, &base.join("a")));
        assert!(is_inside(&base, &base.join("a/../a")));
        assert!(!is_inside(&base, &base.join("up")));
        assert!(!is_inside(&base, &base.join("missing")));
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

    #[rstest]
    #[case::backslashes("Sound\\Vo\\A.MP3", "sound/vo/a.mp3")]
    #[case::mixed("Textures/tx\\Rock.dds", "textures/tx/rock.dds")]
    #[case::unchanged("grass/a.nif", "grass/a.nif")]
    fn game_paths(#[case] path: &str, #[case] expected: &str) {
        assert_eq!(game_path(path), expected);
    }

    #[test]
    fn normalized_paths() {
        assert_eq!(norm_rel("\\./x/"), "x");
        assert_eq!(path_str(Path::new("/a//b/./c/")), "/a/b/c");
    }
}
