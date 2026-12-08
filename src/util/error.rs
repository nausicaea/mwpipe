//! The error type of mwpipe, and the trait `Context` that adds the path to an I/O error.

use std::io;
use std::path::{Path, PathBuf};

/// An error of mwpipe. `main` shows its text, without a backtrace.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A problem that the user can correct.
    #[error("{0}")]
    Message(String),
    /// An HTTP error (the Nexus API, or `get_json`). The caller uses the status to decide if it must use a fallback.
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

    /// The HTTP status of an HTTP error.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
}
