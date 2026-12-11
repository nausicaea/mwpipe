//! The mlox rules for plox, pinned to a commit of DanaePlays/mlox-rules (ADR-0010).
//!
//! plox downloads the newest rules each time it runs, and it does not verify them. mwpipe runs plox with
//! `--no-download` and gives it the rules of the commit in `data/mlox-rules.txt`. mwpipe downloads these
//! files (the image does not contain them, because the rules have no licence) and verifies their SHA-256.

use std::fs;
use std::path::Path;

use crate::bail;
use crate::nexus::http::{Http, download};
use crate::util::{Result, sha256sum};

const PIN_FILE: &str = include_str!("../data/mlox-rules.txt");
const REPO: &str = "DanaePlays/mlox-rules";
/// The maximum size of one rules file (mlox_base.txt has approximately 1.5 MiB).
const MAX_SIZE: u64 = 64 << 20;

/// A commit of the mlox rules and the SHA-256 values of its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub commit: String,
    pub date: String,
    /// (file name, SHA-256)
    pub files: Vec<(String, String)>,
}

impl Pin {
    /// Read the `KEY=value` lines of a pin file. Lines that start with '#' are comments.
    pub fn parse(text: &str) -> Result<Pin> {
        let value = |key: &str| {
            text.lines()
                .filter(|line| !line.starts_with('#'))
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| crate::util::Error::new(format!("The mlox pin file has no {key}")))
        };
        let commit = value("MLOX_RULES_COMMIT")?;
        if commit.len() != 40 || !commit.chars().all(|c| c.is_ascii_hexdigit()) {
            bail!("The mlox pin file has an incorrect commit: {commit:?}");
        }
        let mut files = Vec::new();
        for (name, key) in [("mlox_base.txt", "MLOX_BASE_SHA256"), ("mlox_user.txt", "MLOX_USER_SHA256")] {
            let sha = value(key)?.to_lowercase();
            if sha.len() != 64 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
                bail!("The mlox pin file has an incorrect {key}: {sha:?}");
            }
            files.push((name.to_string(), sha));
        }
        Ok(Pin { commit, date: value("MLOX_RULES_DATE")?, files })
    }

    /// The pin in `data/mlox-rules.txt`.
    pub fn embedded() -> Result<Pin> {
        Pin::parse(PIN_FILE)
    }

    /// The page of the commit on GitHub.
    pub fn url(&self) -> String {
        format!("https://github.com/{REPO}/tree/{}", self.commit)
    }

    fn file_url(&self, name: &str) -> String {
        format!("https://raw.githubusercontent.com/{REPO}/{}/{name}", self.commit)
    }
}

/// The source of the mlox rules for plox: the pinned rules. Tests get a source that uses no network.
#[cfg_attr(test, allow(clippy::unnecessary_wraps))]
pub fn source() -> Result<Box<dyn Source>> {
    #[cfg(test)]
    return Ok(Box::new(tests::NoRules));
    #[cfg(not(test))]
    Ok(Box::new(Pinned::new(Pin::embedded()?, Box::new(crate::nexus::http::UreqHttp::new()))))
}

/// Gives the mlox rules files to plox.
pub trait Source {
    /// The rules, for the log ("of 2026-07-19: <url>").
    fn describe(&self) -> String;
    /// Put the rules files into `dir`.
    fn provide(&self, dir: &Path) -> Result<()>;
}

/// The pinned rules, downloaded with `http`.
pub struct Pinned {
    pin: Pin,
    http: Box<dyn Http>,
}

impl Pinned {
    pub fn new(pin: Pin, http: Box<dyn Http>) -> Self {
        Pinned { pin, http }
    }
}

impl Source for Pinned {
    fn describe(&self) -> String {
        format!("of {}: {}", self.pin.date, self.pin.url())
    }

    /// Download each file that is missing or has a different SHA-256 (the cache keeps the others).
    fn provide(&self, dir: &Path) -> Result<()> {
        for (name, sha) in &self.pin.files {
            let path = dir.join(name);
            if sha256sum(&path).is_ok_and(|actual| actual == *sha) {
                continue;
            }
            download(self.http.as_ref(), &self.pin.file_url(name), &path, None, MAX_SIZE)?;
            let actual = sha256sum(&path)?;
            if actual != *sha {
                let _ = fs::remove_file(&path);
                bail!("{name}: the SHA-256 is {actual}, not {sha} (data/mlox-rules.txt). The download is incorrect.");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::nexus::http::{Request, Response};
    use crate::testutil::dir;
    use crate::util::hex;
    use rstest::rstest;
    use sha2::{Digest, Sha256};
    use std::cell::RefCell;
    use std::rc::Rc;
    use tempfile::TempDir;

    /// A `Source` that writes nothing.
    pub struct NoRules;

    impl Source for NoRules {
        fn describe(&self) -> String {
            "(test)".to_string()
        }

        fn provide(&self, _: &Path) -> Result<()> {
            Ok(())
        }
    }

    /// An `Http` that answers each request with the body `data` and records the URLs.
    struct FakeHttp {
        data: &'static [u8],
        urls: Rc<RefCell<Vec<String>>>,
    }

    impl Http for FakeHttp {
        fn send(&self, request: Request) -> Result<Response> {
            self.urls.borrow_mut().push(request.url);
            Ok(Response { status: 200, body: Box::new(self.data) })
        }
    }

    fn sha(data: &[u8]) -> String {
        hex(&Sha256::digest(data))
    }

    fn pin_text(base: &str, user: &str) -> String {
        format!(
            "# comment\nMLOX_RULES_COMMIT={}\nMLOX_RULES_DATE=2026-07-19\nMLOX_BASE_SHA256={base}\nMLOX_USER_SHA256={user}\n",
            "a".repeat(40)
        )
    }

    fn pinned(data: &'static [u8], base_sha: &str) -> (Pinned, Rc<RefCell<Vec<String>>>) {
        let urls = Rc::new(RefCell::new(Vec::new()));
        let pin = Pin::parse(&pin_text(base_sha, &sha(data))).unwrap();
        (Pinned::new(pin, Box::new(FakeHttp { data, urls: urls.clone() })), urls)
    }

    #[test]
    fn embedded_pin_is_valid() {
        let pin = Pin::embedded().unwrap();
        assert_eq!(pin.files.len(), 2);
        assert!(pin.url().starts_with("https://github.com/DanaePlays/mlox-rules/tree/"));
    }

    #[rstest]
    #[case::short_commit("MLOX_RULES_COMMIT=abc\nMLOX_RULES_DATE=d\nMLOX_BASE_SHA256=x\nMLOX_USER_SHA256=x\n")]
    #[case::missing_date(&pin_text(&"0".repeat(64), &"0".repeat(64)).replace("MLOX_RULES_DATE=2026-07-19\n", ""))]
    #[case::bad_sha(&pin_text("xyz", &"0".repeat(64)))]
    #[case::commented_out(&pin_text(&"0".repeat(64), &"0".repeat(64)).replace("MLOX_RULES_COMMIT", "# MLOX_RULES_COMMIT"))]
    fn incorrect_pins_are_errors(#[case] text: &str) {
        assert!(Pin::parse(text).is_err());
    }

    #[test]
    fn description_has_the_date_and_the_url() {
        let (rules, _) = pinned(b"rules", &sha(b"rules"));
        assert_eq!(
            rules.describe(),
            format!("of 2026-07-19: https://github.com/DanaePlays/mlox-rules/tree/{}", "a".repeat(40))
        );
    }

    #[rstest]
    fn files_are_downloaded_once_from_the_commit(dir: TempDir) {
        let (rules, urls) = pinned(b"rules", &sha(b"rules"));
        rules.provide(dir.path()).unwrap();
        assert_eq!(fs::read(dir.path().join("mlox_base.txt")).unwrap(), b"rules");
        assert_eq!(fs::read(dir.path().join("mlox_user.txt")).unwrap(), b"rules");
        let commit = "a".repeat(40);
        assert_eq!(
            *urls.borrow(),
            [
                format!("https://raw.githubusercontent.com/DanaePlays/mlox-rules/{commit}/mlox_base.txt"),
                format!("https://raw.githubusercontent.com/DanaePlays/mlox-rules/{commit}/mlox_user.txt"),
            ]
        );
        rules.provide(dir.path()).unwrap(); // the cached files are correct: no new download
        assert_eq!(urls.borrow().len(), 2);
    }

    #[rstest]
    fn a_changed_file_is_downloaded_again(dir: TempDir) {
        let (rules, urls) = pinned(b"rules", &sha(b"rules"));
        fs::write(dir.path().join("mlox_base.txt"), "newest rules of plox").unwrap();
        fs::write(dir.path().join("mlox_user.txt"), "rules").unwrap();
        rules.provide(dir.path()).unwrap();
        assert_eq!(fs::read(dir.path().join("mlox_base.txt")).unwrap(), b"rules");
        assert_eq!(urls.borrow().len(), 1);
    }

    #[rstest]
    fn a_download_with_a_different_sha256_is_an_error(dir: TempDir) {
        let (rules, _) = pinned(b"changed upstream", &"0".repeat(64));
        let err = rules.provide(dir.path()).unwrap_err();
        assert!(err.to_string().contains("mlox_base.txt: the SHA-256"), "{err}");
        assert!(!dir.path().join("mlox_base.txt").exists());
    }
}
