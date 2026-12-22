//! File operations: sorted directory lists, copies, moves and the search in PATH.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{Context, Error, Result};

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

/// Make the directory of the file `path`, with the directories above it.
pub fn create_parent(path: &Path) -> Result<()> {
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent).ctx(parent),
        None => Ok(()),
    }
}

/// Write a file, and make its directory first. The data goes to a temporary file, which then gets the name `path`.
/// Thus a stopped run leaves no damaged file.
pub fn write_atomic(path: &Path, data: impl AsRef<[u8]>) -> Result<()> {
    create_parent(path)?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    fs::write(&tmp, data).ctx(&tmp)?;
    fs::rename(&tmp, path).ctx(path)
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

/// Make sure that this process can write in `dir` (a new file) and can change the `files` of `dir` that exist.
/// Call it before long work: a write error after the work loses the work. The error gives the user IDs of the
/// process and of the owner, because a container that runs with a different UID is the usual cause.
pub fn check_writable(dir: &Path, files: &[&str]) -> Result<()> {
    fs::create_dir_all(dir).ctx(dir)?;
    let mut checks = vec![(dir.to_path_buf(), tempfile::NamedTempFile::new_in(dir).map(drop))];
    for file in files {
        let path = dir.join(file);
        if path.is_file() {
            let open = fs::OpenOptions::new().append(true).open(&path).map(drop);
            checks.push((path, open));
        }
    }
    match checks.into_iter().find(|(_, result)| result.is_err()) {
        Some((path, Err(err))) => Err(Error::new(format!(
            "{}: {err}
{}",
            path.display(),
            owner_hint(&path)
        ))),
        _ => Ok(()),
    }
}

/// The user IDs of this process and of the owner of `path`, for the error of `check_writable`.
fn owner_hint(path: &Path) -> String {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid and getegid cannot fail and change nothing
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    let owner = match fs::metadata(path) {
        Ok(meta) => format!("UID {}, GID {}", meta.uid(), meta.gid()),
        Err(_) => "unknown".to_string(),
    };
    format!(
        "mwpipe runs as UID {uid}, GID {gid}. The owner of {} is {owner}. Run mwpipe with the UID and GID of the \
         owner (mwpipe.sh uses your UID and GID, or PUID and PGID), or give the files to the UID of mwpipe.",
        path.display()
    )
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use rstest::rstest;
    use tempfile::TempDir;

    use super::*;
    use crate::testutil::dir;

    #[rstest]
    fn write_atomic_makes_the_directory_and_replaces_the_file(dir: TempDir) {
        let path = dir.path().join("a/b/file.txt");
        write_atomic(&path, "old").unwrap();
        write_atomic(&path, "new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(sorted_dir(path.parent().unwrap()), [path]); // no temporary file stays
    }

    /// Run `f` without the rights of root, because root can write everything. A normal user has no change.
    /// Only Linux can change the user of one thread. On other systems, the test of root fails.
    fn without_root<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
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

    #[rstest]
    #[case::new_directory("new", &[], true)]
    #[case::read_only_directory("ro", &[], false)]
    #[case::read_only_file("rw", &["state.json"], false)]
    #[case::missing_file("rw", &["other.json"], true)]
    fn check_writable_finds_what_mwpipe_cannot_write(
        dir: TempDir,
        #[case] name: &str,
        #[case] files: &[&str],
        #[case] ok: bool,
    ) {
        without_root(dir.path(), || {
            let (ro, rw) = (dir.path().join("ro"), dir.path().join("rw"));
            fs::create_dir_all(&ro).unwrap();
            fs::create_dir_all(&rw).unwrap();
            fs::write(rw.join("state.json"), "{}").unwrap();
            fs::set_permissions(rw.join("state.json"), fs::Permissions::from_mode(0o444)).unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            let result = check_writable(&dir.path().join(name), files);
            assert_eq!(result.is_ok(), ok, "{result:?}");
            if let Err(err) = result {
                assert!(err.to_string().contains("mwpipe runs as UID"), "{err}");
            }
            assert_eq!(sorted_dir(&rw).len(), 1, "the check leaves no file");
        });
    }
}
