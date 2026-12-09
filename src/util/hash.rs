//! MD5 and SHA-256 values of files, and hex text.

use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::Path;

use md5::{Digest, Md5};
use sha2::Sha256;

use super::{Context, Result};

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(2 * bytes.len()), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

pub fn md5sum(path: &Path) -> Result<String> {
    file_digest::<Md5>(path)
}

pub fn sha256sum(path: &Path) -> Result<String> {
    file_digest::<Sha256>(path)
}

/// The digest of a file as hex text.
fn file_digest<D: Digest>(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).ctx(path)?;
    let mut digest = D::new();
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
