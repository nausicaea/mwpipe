//! A small reader for TES3 plugins (.esm, .esp, .omwaddon): the header record and the sub-records.
//!
//! Record layout: tag (4 bytes), data size (u32), an unused u32, flags (u32), then the sub-records. Each
//! sub-record is a tag (4 bytes), a size (u32) and the data.

use std::fs;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::util::{Context, Result, decode_cp1252};

/// The record flag of a deleted record.
pub const DELETED: u32 = 0x20;

/// Read the header record of a TES3-format plugin: the open file (after the header) and the header data.
/// None for anything else.
pub fn read_header(path: &Path) -> Option<(fs::File, Vec<u8>)> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != b"TES3" {
        return None;
    }
    let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    let mut data = Vec::new();
    (&mut f).take(size).read_to_end(&mut data).ok()?;
    Some((f, data))
}

/// The sub-records of a record body: (tag, data).
pub fn subrecords(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let tag = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body = &data[(pos + 8).min(data.len())..(pos + 8).saturating_add(size).min(data.len())];
        pos = pos.saturating_add(8).saturating_add(size);
        Some((tag, body))
    })
}

/// A string sub-record: the text up to the first NUL.
pub fn zstring(data: &[u8]) -> String {
    decode_cp1252(data.split(|&b| b == 0).next().unwrap_or(&[]))
}

/// Call `visit` with (tag, flags, data) for each record whose tag is in `wanted`, in file order. Skip the other
/// records without reading them, so that the scan of a large master is fast. A truncated record ends the scan.
pub fn for_each_record(path: &Path, wanted: &[&[u8; 4]], mut visit: impl FnMut(&[u8], u32, &[u8])) -> Result<()> {
    let mut reader = BufReader::new(fs::File::open(path).ctx(path)?);
    loop {
        let mut head = [0u8; 16];
        let mut got = 0;
        while got < head.len() {
            match reader.read(&mut head[got..]).ctx(path)? {
                0 => return Ok(()),
                n => got += n,
            }
        }
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;
        let flags = u32::from_le_bytes([head[12], head[13], head[14], head[15]]);
        if wanted.iter().any(|tag| head[..4] == tag[..]) {
            let mut data = Vec::new();
            (&mut reader).take(size).read_to_end(&mut data).ctx(path)?;
            if data.len() as u64 != size {
                return Ok(());
            }
            visit(&head[..4], flags, &data);
        } else {
            reader.seek_relative(size as i64).ctx(path)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, record, tes3, touch};
    use rstest::rstest;
    use tempfile::TempDir;

    #[rstest]
    fn records_of_the_wanted_types_in_file_order(dir: TempDir) {
        let path = dir.path().join("a.esp");
        let data = [
            tes3(&[]),
            record(b"NPC_", &[(b"NAME", b"a\0")]),
            record(b"STAT", &[(b"NAME", b"s\0")]),
            record(b"INFO", &[(b"INAM", b"1\0")]),
        ]
        .concat();
        touch(&path, &data);
        let mut seen = Vec::new();
        for_each_record(&path, &[b"NPC_", b"INFO"], |tag, flags, data| {
            let name = subrecords(data).next().map(|(_, b)| zstring(b)).unwrap_or_default();
            seen.push((String::from_utf8_lossy(tag).into_owned(), flags, name));
        })
        .unwrap();
        assert_eq!(seen, [("NPC_".to_string(), 0, "a".to_string()), ("INFO".to_string(), 0, "1".to_string())]);
    }

    #[rstest]
    fn a_truncated_record_ends_the_scan(dir: TempDir) {
        let mut data = [tes3(&[]), record(b"INFO", &[(b"INAM", b"1\0")])].concat();
        data.truncate(data.len() - 2);
        let path = touch(&dir.path().join("a.esp"), &data);
        let mut count = 0;
        for_each_record(&path, &[b"INFO"], |_, _, _| count += 1).unwrap();
        assert_eq!(count, 0);
    }

    #[rstest]
    #[case::size_after_the_end(&[(b"NAME", 100, "ab")], &["NAME=ab"])]
    #[case::largest_size(&[(b"NAME", u32::MAX, "ab")], &["NAME=ab"])]
    #[case::size_zero(&[(b"NAME", 0, ""), (b"FNAM", 1, "x")], &["NAME=", "FNAM=x"])]
    fn a_subrecord_stays_inside_its_record(#[case] subs: &[(&[u8; 4], u32, &str)], #[case] expected: &[&str]) {
        let data: Vec<u8> =
            subs.iter().flat_map(|(t, n, d)| [&t[..], &n.to_le_bytes(), d.as_bytes()].concat()).collect();
        let found: Vec<String> = subrecords(&data)
            .map(|(tag, body)| format!("{}={}", String::from_utf8_lossy(tag), String::from_utf8_lossy(body)))
            .collect();
        assert_eq!(found, expected);
    }

    #[rstest]
    #[case::empty(b"")]
    #[case::short_header(b"TES3\0\0")]
    #[case::other_format(b"TES4\0\0\0\0\0\0\0\0\0\0\0\0")]
    fn a_file_without_a_tes3_header_is_not_a_plugin(dir: TempDir, #[case] data: &[u8]) {
        assert!(read_header(&touch(&dir.path().join("a.esp"), data)).is_none());
    }
}
