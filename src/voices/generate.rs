//! Generation: the TTS service, the MP3 encoder, the cache and the output directory.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use indexmap::IndexMap;
use sha2::{Digest, Sha256};

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Context, Result, hex, load_json_or_default, safe_join, save_json, sorted_dir};

use super::Dir;
use super::config::{TtsConfig, VoiceConfig};

/// The largest audio answer for one line.
const MAX_AUDIO: u64 = 64 << 20;

/// One file to make.
#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    /// The directory below Sound/Vo/AIV and the info ID.
    pub path: Dir,
    pub voice: String,
    pub text: String,
    /// The name of the file in the cache.
    pub key: String,
}

/// The cache key of a file: a change of the model, the voice, the bitrate or the text makes a new file.
pub fn cache_key(cfg: &VoiceConfig, voice: &str, text: &str) -> String {
    let raw = serde_json::json!([cfg.tts.model, voice, cfg.output.bitrate, text]).to_string();
    hex(&Sha256::digest(raw.as_bytes()))
}

/// A TTS service. Workers call it from more than one thread. Tests replace it.
pub trait Tts: Sync {
    /// The audio of one line.
    fn speak(&self, cfg: &TtsConfig, voice: &str, text: &str) -> Result<Vec<u8>>;
    /// Stop before the generation if the service does not answer.
    fn check(&self, cfg: &TtsConfig) -> Result<()>;
}

/// Changes audio to an MP3 file. Tests replace it.
pub trait Encoder {
    fn encode(&self, audio: &[u8], target: &Path, bitrate: &str) -> Result<()>;
}

/// The encoder of the container: ffmpeg.
pub struct FfmpegEncoder;

impl Encoder for FfmpegEncoder {
    fn encode(&self, audio: &[u8], target: &Path, bitrate: &str) -> Result<()> {
        crate::tools::encode_mp3(audio, target, bitrate)
    }
}

/// The optional key of the TTS service: the file in TTS_API_KEY_FILE, or TTS_API_KEY.
pub fn api_key() -> Option<String> {
    api_key_from(std::env::var("TTS_API_KEY_FILE").ok(), std::env::var("TTS_API_KEY").ok())
}

fn api_key_from(file: Option<String>, value: Option<String>) -> Option<String> {
    let from_file = file.filter(|f| !f.is_empty()).and_then(|f| fs::read_to_string(f).ok());
    from_file.or(value).map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

/// A server with the OpenAI-compatible speech endpoint (LocalAI, Kokoro-FastAPI, openedai-speech, ...).
pub struct HttpTts<H: Http + Sync = UreqHttp> {
    http: H,
    key: Option<String>,
}

impl HttpTts {
    pub fn new() -> Self {
        HttpTts { http: UreqHttp::new(), key: api_key() }
    }
}

impl<H: Http + Sync> HttpTts<H> {
    fn headers(&self) -> Vec<(String, String)> {
        // `redirect` sends this header again only to the same host
        self.key.iter().map(|key| ("authorization".to_string(), format!("Bearer {key}"))).collect()
    }
}

impl<H: Http + Sync> Tts for HttpTts<H> {
    fn speak(&self, cfg: &TtsConfig, voice: &str, text: &str) -> Result<Vec<u8>> {
        let body = serde_json::json!({"model": cfg.model, "voice": voice, "input": text, "response_format": "wav"});
        let mut headers = self.headers();
        headers.push(("content-type".into(), "application/json".into()));
        let response = self.http.send(Request {
            method: "POST".into(),
            url: format!("{}/audio/speech", cfg.endpoint),
            headers,
            body: Body::Bytes(body.to_string().into_bytes()),
            timeout: Duration::from_secs(cfg.timeout),
        })?;
        let status = response.status;
        let mut audio = Vec::new();
        response.body.take(MAX_AUDIO + 1).read_to_end(&mut audio)?;
        if status >= 400 {
            let answer: String = String::from_utf8_lossy(&audio).chars().take(200).collect();
            bail!("the TTS service answered with HTTP {status}: {}", answer.trim());
        }
        if audio.len() as u64 > MAX_AUDIO {
            bail!("the audio of one line is larger than {} MiB", MAX_AUDIO >> 20);
        }
        Ok(audio)
    }

    fn check(&self, cfg: &TtsConfig) -> Result<()> {
        let request = Request {
            method: "GET".into(),
            url: format!("{}/models", cfg.endpoint),
            headers: self.headers(),
            body: Body::Empty,
            timeout: Duration::from_secs(30),
        };
        // Any HTTP answer is good: the server runs. Not every server has /models.
        match self.http.send(request) {
            Ok(_) => Ok(()),
            Err(err) => bail!("The TTS service at {} does not answer: {err}", cfg.endpoint),
        }
    }
}

fn cached(cache: &Path, job: &Job) -> std::path::PathBuf {
    cache.join(format!("{}.mp3", job.key))
}

/// Return true if a job has no file in the cache.
pub fn needs_generation(jobs: &IndexMap<Dir, Job>, cache: &Path) -> bool {
    jobs.values().any(|job| !cached(cache, job).is_file())
}

/// Make the files that are not in the cache. Workers ask the TTS service; this thread encodes the answers.
/// A failed line does not stop the others. Return the targets that failed.
pub fn run_jobs(
    jobs: &IndexMap<Dir, Job>,
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    encoder: &dyn Encoder,
) -> Result<Vec<String>> {
    fs::create_dir_all(cache).ctx(cache)?;
    let mut todo: IndexMap<&str, &Job> = IndexMap::new();
    for job in jobs.values().filter(|job| !cached(cache, job).is_file()) {
        todo.entry(job.key.as_str()).or_insert(job);
    }
    if todo.is_empty() {
        return Ok(Vec::new());
    }
    log::info!("voices: making {} files with {}", todo.len(), cfg.tts.endpoint);
    let queue = Mutex::new(todo.values().copied());
    let (sender, answers) = mpsc::channel::<(&Job, Result<Vec<u8>>)>();
    let mut failed = Vec::new();
    std::thread::scope(|scope| {
        for _ in 0..cfg.tts.concurrency.min(todo.len()) {
            let (sender, queue) = (sender.clone(), &queue);
            scope.spawn(move || {
                loop {
                    let next = queue.lock().map(|mut q| q.next()).unwrap_or(None);
                    let Some(job) = next else { break };
                    if sender.send((job, tts.speak(&cfg.tts, &job.voice, &job.text))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (done, (job, audio)) in answers.into_iter().enumerate() {
            let result = audio.and_then(|audio| encoder.encode(&audio, &cached(cache, job), &cfg.output.bitrate));
            if let Err(err) = result {
                log::warn!("voices: {} failed: {err}", job.path.join("/"));
                failed.push(job.path.join("/"));
            }
            if (done + 1) % 100 == 0 {
                log::info!("voices: {}/{}", done + 1, todo.len());
            }
        }
    });
    Ok(failed)
}

/// Remove the empty directories below `dir` (not `dir`). Do not follow symlinks.
fn remove_empty_dirs(dir: &Path) {
    for child in sorted_dir(dir) {
        if fs::symlink_metadata(&child).is_ok_and(|m| m.is_dir()) {
            remove_empty_dirs(&child);
            let _ = fs::remove_dir(&child); // fails if the directory is not empty
        }
    }
}

/// Copy the files from the cache to `out_dir`/Sound/Vo/AIV. Remove the files of the last run that the
/// plan no longer has. The manifest (target -> cache key) records the files of the step. Return the number
/// of removed files.
pub fn apply(jobs: &IndexMap<Dir, Job>, cache: &Path, out_dir: &Path, manifest_file: &Path) -> Result<usize> {
    let old: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut new = BTreeMap::new();
    let base = out_dir.join("Sound").join("Vo").join("AIV");
    for (path, job) in jobs {
        let source = cached(cache, job);
        if !source.is_file() {
            continue;
        }
        let rel = format!("{}.mp3", path.join("/"));
        // the IDs come from plugins: keep the file inside its directory
        let target = match safe_join(&base, &rel) {
            Ok(target) => target,
            Err(err) => {
                log::warn!("voices: skipping {rel}: {err}");
                continue;
            }
        };
        if old.get(&rel) != Some(&job.key) || !target.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).ctx(parent)?;
            }
            fs::copy(&source, &target).ctx(&target)?;
        }
        new.insert(rel, job.key.clone());
    }
    let mut removed = 0;
    for rel in old.keys().filter(|rel| !new.contains_key(*rel)) {
        if safe_join(&base, rel).is_ok_and(|target| fs::remove_file(target).is_ok()) {
            removed += 1;
        }
    }
    remove_empty_dirs(&base);
    save_json(manifest_file, &new)?;
    Ok(removed)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::nexus::Response;
    use crate::testutil::{dir, touch};
    use crate::util::Error;
    use rstest::rstest;
    use serde_json::Value;
    use tempfile::TempDir;

    /// A TTS service that gives the text as audio and records the calls. "fail" in a text gives an error.
    #[derive(Default)]
    pub struct FakeTts {
        pub calls: Mutex<Vec<(String, String)>>,
    }

    impl Tts for FakeTts {
        fn speak(&self, _: &TtsConfig, voice: &str, text: &str) -> Result<Vec<u8>> {
            self.calls.lock().unwrap().push((voice.to_string(), text.to_string()));
            if text.contains("fail") {
                bail!("boom");
            }
            Ok(text.as_bytes().to_vec())
        }

        fn check(&self, _: &TtsConfig) -> Result<()> {
            Ok(())
        }
    }

    /// Writes the audio as it is.
    pub struct CopyEncoder;

    impl Encoder for CopyEncoder {
        fn encode(&self, audio: &[u8], target: &Path, _: &str) -> Result<()> {
            fs::write(target, audio).ctx(target)
        }
    }

    /// A request: (method, url, headers, JSON body).
    type Sent = (String, String, Vec<(String, String)>, Option<Value>);

    /// An `Http` that answers with one status and body, and records the requests.
    struct FakeHttp {
        answer: Option<(u16, Vec<u8>)>,
        sent: Mutex<Vec<Sent>>,
    }

    impl Http for FakeHttp {
        fn send(&self, request: Request) -> Result<Response> {
            let body = match &request.body {
                Body::Bytes(b) => serde_json::from_slice(b).ok(),
                _ => None,
            };
            self.sent.lock().unwrap().push((request.method, request.url, request.headers, body));
            let Some((status, bytes)) = self.answer.clone() else { return Err(Error::new("connection refused")) };
            Ok(Response { status, body: Box::new(std::io::Cursor::new(bytes)) })
        }
    }

    fn http_tts(answer: Option<(u16, &[u8])>, key: Option<&str>) -> HttpTts<FakeHttp> {
        let http = FakeHttp { answer: answer.map(|(s, b)| (s, b.to_vec())), sent: Mutex::new(Vec::new()) };
        HttpTts { http, key: key.map(String::from) }
    }

    fn cfg() -> VoiceConfig {
        VoiceConfig::parse("[tts]\nendpoint = \"http://tts/v1\"\nmodel = \"m\"\n").unwrap()
    }

    #[test]
    fn speak_posts_the_openai_request() {
        let tts = http_tts(Some((200, b"RIFF-audio")), Some("secret"));
        assert_eq!(tts.speak(&cfg().tts, "dunmer-m", "Hello.").unwrap(), b"RIFF-audio");
        let sent = tts.http.sent.lock().unwrap();
        let (method, url, headers, body) = &sent[0];
        assert_eq!((method.as_str(), url.as_str()), ("POST", "http://tts/v1/audio/speech"));
        assert!(headers.contains(&("authorization".to_string(), "Bearer secret".to_string())));
        let expected =
            serde_json::json!({"model": "m", "voice": "dunmer-m", "input": "Hello.", "response_format": "wav"});
        assert_eq!(body.as_ref(), Some(&expected));
    }

    #[rstest]
    #[case::ok(Some((200, &b""[..])), None, true)]
    #[case::no_models_endpoint(Some((404, &b""[..])), None, true)]
    #[case::down(None, None, false)]
    fn check_needs_an_answer(#[case] answer: Option<(u16, &[u8])>, #[case] key: Option<&str>, #[case] ok: bool) {
        assert_eq!(http_tts(answer, key).check(&cfg().tts).is_ok(), ok);
    }

    #[test]
    fn an_error_status_is_an_error_without_the_key() {
        let tts = http_tts(Some((500, b"model not loaded")), Some("secret"));
        let err = tts.speak(&cfg().tts, "v", "t").unwrap_err().to_string();
        assert!(err.contains("HTTP 500: model not loaded") && !err.contains("secret"), "{err}");
        let without_key = http_tts(Some((200, b"x")), None);
        without_key.speak(&cfg().tts, "v", "t").unwrap();
        assert!(without_key.http.sent.lock().unwrap()[0].2.iter().all(|(name, _)| name != "authorization"));
    }

    #[rstest]
    #[case::file(Some("from-file\n"), Some("env"), Some("from-file"))]
    #[case::env(None, Some(" env "), Some("env"))]
    #[case::empty(Some(""), Some(""), None)]
    #[case::none(None, None, None)]
    fn api_key_from_file_or_environment(
        dir: TempDir,
        #[case] file: Option<&str>,
        #[case] value: Option<&str>,
        #[case] expected: Option<&str>,
    ) {
        let file = file.map(|text| touch(&dir.path().join("key"), text.as_bytes()).display().to_string());
        assert_eq!(api_key_from(file, value.map(String::from)).as_deref(), expected);
    }

    fn job(id: &str, text: &str) -> Job {
        Job {
            path: vec!["nord".into(), "m".into(), id.into()],
            voice: "v".into(),
            text: text.into(),
            key: format!("k{id}"),
        }
    }

    fn jobs(list: &[Job]) -> IndexMap<Dir, Job> {
        list.iter().map(|j| (j.path.clone(), j.clone())).collect()
    }

    #[rstest]
    fn failures_are_reported_and_the_others_continue(dir: TempDir) {
        let jobs = jobs(&[job("0", "t0"), job("1", "fail"), job("2", "t2")]);
        let tts = FakeTts::default();
        let (failed, _) =
            crate::util::capture_logs(|| run_jobs(&jobs, &cfg(), dir.path(), &tts, &CopyEncoder).unwrap());
        assert_eq!(failed, ["nord/m/1"]);
        let names: Vec<String> = sorted_dir(dir.path()).iter().map(|p| crate::util::file_name(p)).collect();
        assert_eq!(names, ["k0.mp3", "k2.mp3"]);
        assert!(needs_generation(&jobs, dir.path()));
        tts.calls.lock().unwrap().clear();
        run_jobs(&jobs, &cfg(), dir.path(), &tts, &CopyEncoder).unwrap();
        assert_eq!(tts.calls.lock().unwrap().len(), 1); // the cache has the others
    }

    #[rstest]
    fn apply_copies_and_removes_old_files(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        let (a, b) = (job("1", "a"), job("2", "b"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&cache.join("k2.mp3"), b"b");
        assert_eq!(apply(&jobs(&[a.clone(), b]), &cache, &out, &manifest).unwrap(), 0);
        let base = out.join("Sound/Vo/AIV/nord/m");
        assert!(base.join("1.mp3").is_file() && base.join("2.mp3").is_file());
        let mut escape = job("3", "c");
        escape.path = vec!["..".into(), "..".into(), "..".into(), "x".into()];
        touch(&cache.join("k3.mp3"), b"c");
        let (removed, _) = crate::util::capture_logs(|| apply(&jobs(&[a, escape]), &cache, &out, &manifest).unwrap());
        assert_eq!(removed, 1);
        assert!(!base.join("2.mp3").exists() && !dir.path().join("x.mp3").exists());
        assert_eq!(apply(&jobs(&[]), &cache, &out, &manifest).unwrap(), 1);
        assert!(!out.join("Sound/Vo/AIV/nord").exists());
    }

    #[test]
    fn cache_key_changes_with_each_input() {
        let base = cache_key(&cfg(), "v", "t");
        let mut other = cfg();
        other.output.bitrate = "96k".into();
        assert_eq!(base.len(), 64);
        assert!(base != cache_key(&cfg(), "w", "t") && base != cache_key(&cfg(), "v", "u"));
        assert!(base != cache_key(&other, "v", "t"));
    }
}
