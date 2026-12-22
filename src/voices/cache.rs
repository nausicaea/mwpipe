//! The files to make (`Job`), and their audio in the cache. The name of a cache file is the hash of the model, the
//! voice and the text, thus files with the same text and voice share one cache file.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use sha2::{Digest, Sha256};

use crate::util::hex;

use super::Dir;
use super::config::VoiceConfig;

/// One file to make.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    /// The directory below Sound/Vo/AIV and the info ID.
    pub path: Dir,
    pub voice: String,
    pub text: String,
    /// The name of the file in the cache.
    pub key: String,
    /// The plugin that adds the line first (`records::Info::source`). The file goes into the output directory
    /// of this plugin.
    pub source: String,
}

/// The cache key of a file: a change of the model, the voice, the text or the language makes a new file. Without a
/// language, the key has only the first three values, thus the files of mwpipe versions without the setting stay good.
pub fn cache_key(cfg: &VoiceConfig, voice: &str, text: &str) -> String {
    let mut parts = vec![cfg.tts.model.as_str(), voice, text];
    parts.extend(cfg.tts.language.as_deref());
    let raw = serde_json::json!(parts).to_string();
    hex(&Sha256::digest(raw.as_bytes()))
}

/// Return true if `name` is the name of a file in the cache: 64 lower-case hex digits and `.mp3`.
pub fn is_cache_name(name: &str) -> bool {
    name.strip_suffix(".mp3")
        .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The file of a job in the cache.
pub fn cached(cache: &Path, job: &Job) -> PathBuf {
    cache.join(format!("{}.mp3", job.key))
}

/// Return true if a job has no file in the cache.
pub fn needs_generation(jobs: &IndexMap<Dir, Job>, cache: &Path) -> bool {
    jobs.values().any(|job| !cached(cache, job).is_file())
}

/// The texts that are not in the cache: the first job of each cache key, in the order of the jobs.
pub fn pending<'a>(jobs: &'a IndexMap<Dir, Job>, cache: &Path) -> IndexMap<&'a str, &'a Job> {
    let mut todo: IndexMap<&str, &Job> = IndexMap::new();
    for job in jobs.values().filter(|job| !cached(cache, job).is_file()) {
        todo.entry(job.key.as_str()).or_insert(job);
    }
    todo
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::voices::tts::tests::cfg;

    pub fn job(id: &str, text: &str) -> Job {
        Job {
            path: vec!["nord".into(), "m".into(), id.into()],
            voice: "v".into(),
            text: text.into(),
            key: format!("k{id}"),
            source: "Mod.esp".into(),
        }
    }

    pub fn jobs(list: &[Job]) -> IndexMap<Dir, Job> {
        list.iter().map(|j| (j.path.clone(), j.clone())).collect()
    }

    #[test]
    fn cache_key_changes_with_each_input() {
        let base = cache_key(&cfg(), "v", "t");
        let mut other = cfg();
        other.tts.model = "other".into();
        assert_eq!(base.len(), 64);
        assert!(base != cache_key(&cfg(), "w", "t") && base != cache_key(&cfg(), "v", "u"));
        assert!(base != cache_key(&other, "v", "t"));
        let mut english = cfg();
        english.tts.language = Some("en".into());
        assert!(base != cache_key(&english, "v", "t"));
    }

    /// The files in the cache of a user stay good: this key never changes.
    #[test]
    fn cache_key_without_a_language_stays_the_same() {
        assert_eq!(cache_key(&cfg(), "v", "t"), hex(&Sha256::digest(br#"["m","v","t"]"#)));
    }
}
