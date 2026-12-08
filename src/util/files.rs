//! File operations: sorted directory lists, copies, moves and the search in PATH.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{Context, Result};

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
