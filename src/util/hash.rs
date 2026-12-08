//! MD5 values of files, and hex text.

use std::fs;
use std::io::Read;
use std::path::Path;

use md5::{Digest, Md5};

use super::{Context, Result};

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
