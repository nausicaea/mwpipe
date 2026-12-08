//! A small reader for TES3 plugins (.esm, .esp, .omwaddon): the header record and the sub-records.
//!
//! Record layout: tag (4 bytes), data size (u32), an unused u32, flags (u32), then the sub-records. Each
//! sub-record is a tag (4 bytes), a size (u32) and the data.

use std::fs;
use std::io::Read;
use std::path::Path;

use crate::util::decode_cp1252;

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
