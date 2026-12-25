//! A small reader for Morrowind (TES3) BSA archives: the file names and the file contents.
//!
//! Layout: version (u32, 0x100), the offset of the hash table after the 12-byte header (u32), the file count
//! (u32). Then a (size, offset) pair for each file, a name offset for each file, the names (each ends with a
//! zero byte), and a hash for each file. The file data comes after the hashes. The offsets of the files start
//! at the data. The data is not compressed.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::bail;
use crate::util::{Context, Result};

/// The largest file that `read` reads from an archive.
const MAX_FILE: u64 = 64 << 20;
/// The longest file name in an archive (Windows permits 260 characters in a path). The names can overlap: without
/// this limit, a small damaged archive uses all the memory.
const MAX_NAME: usize = 260;
/// The first bytes of the archives of Oblivion, Skyrim (BSA) and Fallout 4 (BA2).
const NEWER_FORMATS: [&[u8; 4]; 2] = [b"BSA\0", b"BTDX"];

/// One file in a BSA.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The name as it is in the archive, for example `sound\vo\d\m\hlo_dm001.mp3`.
    pub name: String,
    pub size: u32,
    /// The position of the data from the start of the archive.
    pub start: u64,
}

/// The files in a BSA. If the file is not a BSA, or a part of its table is not correct, give a warning and return [].
pub fn entries(path: &Path) -> Vec<Entry> {
    read_table(path).unwrap_or_else(|err| {
        log::warn!("mwpipe cannot read the archive {}, thus it ignores all files in it: {err}", path.display());
        Vec::new()
    })
}

/// Return an error if the BSA is damaged. OpenMW and the tools read the archives of `openmw.cfg`, and some of them have
/// no limit for the names. mwpipe cannot examine the formats of the newer games, which OpenMW can read: no error.
pub fn check(path: &Path) -> Result<()> {
    let mut magic = [0u8; 4];
    let complete = fs::File::open(path).ctx(path)?.read_exact(&mut magic).is_ok();
    if complete && NEWER_FORMATS.contains(&&magic) {
        return Ok(());
    }
    read_table(path).map(drop)
}

fn read_table(path: &Path) -> Result<Vec<Entry>> {
    let mut f = fs::File::open(path).ctx(path)?;
    let length = f.metadata().ctx(path)?.len();
    let mut head = [0u8; 12];
    if f.read_exact(&mut head).is_err() {
        bail!("it has no complete header");
    }
    let word = |b: &[u8], i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (magic, hash_offset, count) = (word(&head, 0), word(&head, 4) as u64, word(&head, 8) as u64);
    if magic != 0x100 {
        bail!("it is not a BSA of Morrowind");
    }
    if 12 * count > hash_offset {
        bail!("its table is too small for {count} files");
    }
    let mut table = Vec::new();
    (&mut f).take(hash_offset).read_to_end(&mut table).ctx(path)?;
    if (table.len() as u64) < hash_offset {
        bail!("its table is not complete");
    }
    let names = &table[12 * count as usize..];
    let data_start = 12 + hash_offset + 8 * count;
    let mut found = Vec::new();
    for i in 0..count as usize {
        let (size, offset) = (word(&table, 8 * i), word(&table, 8 * i + 4) as u64);
        let name_at = word(&table, 8 * count as usize + 4 * i) as usize;
        let Some(rest) = names.get(name_at..) else {
            bail!("the name of file {} is not in its table", i + 1);
        };
        let Some(end) = rest.iter().take(MAX_NAME + 1).position(|&b| b == 0) else {
            bail!("the name of file {} has no end or is longer than {MAX_NAME} bytes", i + 1);
        };
        let name: String = rest[..end].iter().map(|&b| b as char).collect();
        let start = data_start + offset;
        if start + u64::from(size) > length {
            bail!("the data of file {} is not in the archive", i + 1);
        }
        found.push(Entry { name, size, start });
    }
    Ok(found)
}

/// The file names in a BSA. See `entries` for a file that is not correct.
pub fn names(path: &Path) -> Vec<String> {
    entries(path).into_iter().map(|e| e.name).collect()
}

/// The contents of one file of a BSA.
pub fn read(path: &Path, entry: &Entry) -> Result<Vec<u8>> {
    if entry.size as u64 > MAX_FILE {
        bail!("{} in {} is larger than {} MiB", entry.name, path.display(), MAX_FILE >> 20);
    }
    let mut f = fs::File::open(path).ctx(path)?;
    f.seek(SeekFrom::Start(entry.start)).ctx(path)?;
    let mut data = Vec::with_capacity(entry.size as usize);
    f.take(entry.size as u64).read_to_end(&mut data).ctx(path)?;
    if data.len() != entry.size as usize {
        bail!("{} in {} is not complete", entry.name, path.display());
    }
    Ok(data)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::{dir, touch};
    use crate::util::capture_logs;
    use rstest::rstest;
    use tempfile::TempDir;

    /// A BSA with these files.
    pub fn bsa_with(files: &[(&str, &[u8])]) -> Vec<u8> {
        let count = files.len() as u32;
        let mut names = Vec::new();
        let mut name_offsets = Vec::new();
        for (name, _) in files {
            name_offsets.push(names.len() as u32);
            names.extend(name.bytes().chain([0]));
        }
        let mut out = Vec::new();
        for word in [0x100, 12 * count + names.len() as u32, count] {
            out.extend(u32::to_le_bytes(word));
        }
        let mut offset = 0u32;
        for (_, data) in files {
            out.extend(u32::to_le_bytes(data.len() as u32));
            out.extend(u32::to_le_bytes(offset));
            offset += data.len() as u32;
        }
        for name_offset in name_offsets {
            out.extend(u32::to_le_bytes(name_offset));
        }
        out.extend(&names);
        out.extend(vec![0; 8 * files.len()]); // hashes
        for (_, data) in files {
            out.extend(*data);
        }
        out
    }

    /// A BSA with these file names and no data.
    pub fn bsa(names: &[&str]) -> Vec<u8> {
        bsa_with(&names.iter().map(|n| (*n, &b""[..])).collect::<Vec<_>>())
    }

    #[rstest]
    fn names_and_contents_are_read(dir: TempDir) {
        let path =
            touch(&dir.path().join("a.bsa"), &bsa_with(&[("textures\\tx_a.dds", b"abc"), ("meshes\\m.nif", b"de")]));
        assert_eq!(names(&path), ["textures\\tx_a.dds", "meshes\\m.nif"]);
        let found = entries(&path);
        assert_eq!(read(&path, &found[0]).unwrap(), b"abc");
        assert_eq!(read(&path, &found[1]).unwrap(), b"de");
    }

    #[rstest]
    #[case::junk(b"x".to_vec(), "no complete header")]
    #[case::wrong_version([u32::to_le_bytes(0x200), u32::to_le_bytes(0), u32::to_le_bytes(0)].concat(), "not a BSA of Morrowind")]
    #[case::too_many_files([u32::to_le_bytes(0x100), u32::to_le_bytes(12), u32::to_le_bytes(2)].concat(), "too small for 2 files")]
    #[case::short_table([u32::to_le_bytes(0x100), u32::to_le_bytes(100), u32::to_le_bytes(2)].concat(), "table is not complete")]
    #[case::name_outside([&bsa(&["a"])[..20], &u32::to_le_bytes(9), &bsa(&["a"])[24..]].concat(), "name of file 1 is not in its table")]
    #[case::data_outside(bsa_with(&[("a", b"abc")])[..36].to_vec(), "data of file 1 is not in the archive")]
    fn an_incorrect_archive_gives_a_warning(dir: TempDir, #[case] data: Vec<u8>, #[case] expected: &str) {
        let path = touch(&dir.path().join("x.bsa"), &data);
        let (found, logs) = capture_logs(|| entries(&path));
        assert!(found.is_empty());
        assert!(check(&path).unwrap_err().to_string().contains(expected));
        assert!(
            matches!(&logs[..], [(log::Level::Warn, m)] if m.contains("x.bsa") && m.contains(expected)),
            "{logs:?}"
        );
    }

    #[rstest]
    #[case::morrowind(bsa(&["a"]))]
    #[case::oblivion(b"BSA\0\x67\0\0\0".to_vec())]
    #[case::fallout_4(b"BTDX".to_vec())]
    fn a_correct_or_newer_archive_passes_the_check(dir: TempDir, #[case] data: Vec<u8>) {
        check(&touch(&dir.path().join("a.bsa"), &data)).unwrap();
    }

    /// The names can overlap: without a limit, each name has the full table.
    #[rstest]
    #[case::longest_name(MAX_NAME, true, 1)]
    #[case::name_too_long(MAX_NAME + 1, true, 0)]
    #[case::no_zero_byte(MAX_NAME, false, 0)]
    fn the_length_of_a_name_has_a_limit(
        dir: TempDir,
        #[case] length: usize,
        #[case] zero: bool,
        #[case] expected: usize,
    ) {
        let mut data = bsa(&["a".repeat(length).as_str()]);
        if !zero {
            data[12 + 12 + length] = b'a'; // the header, the tables of one file, then the name
            data[4..8].copy_from_slice(&u32::to_le_bytes(12 + length as u32 + 1));
        }
        let path = touch(&dir.path().join("a.bsa"), &data);
        let (found, logs) = capture_logs(|| entries(&path));
        assert_eq!(found.len(), expected);
        assert_eq!(logs.iter().any(|(_, m)| m.contains("longer than 260 bytes")), expected == 0, "{logs:?}");
    }

    #[rstest]
    fn a_damaged_entry_is_an_error(dir: TempDir) {
        let path = touch(&dir.path().join("a.bsa"), &bsa_with(&[("a", b"abc")]));
        let mut entry = entries(&path).remove(0);
        entry.size = 10;
        assert!(read(&path, &entry).is_err());
    }

    #[rstest]
    fn a_very_large_entry_is_not_read(dir: TempDir) {
        let path = touch(&dir.path().join("a.bsa"), &bsa_with(&[("a", b"abc")]));
        let mut entry = entries(&path).remove(0);
        entry.size = u32::try_from(MAX_FILE).unwrap() + 1;
        assert!(read(&path, &entry).unwrap_err().to_string().contains("larger than 64 MiB"));
    }
}
