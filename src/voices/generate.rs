//! Generation: the TTS service, the cache and the output directory.

use std::collections::{BTreeMap, HashMap};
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
use super::cloning::Speaker;
use super::config::{TtsConfig, VoiceConfig};

/// The largest audio answer for one line.
pub const MAX_AUDIO: u64 = 64 << 20;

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

/// The cache key of a file: a change of the model, the voice or the text makes a new file.
pub fn cache_key(cfg: &VoiceConfig, voice: &str, text: &str) -> String {
    let raw = serde_json::json!([cfg.tts.model, voice, text]).to_string();
    hex(&Sha256::digest(raw.as_bytes()))
}

/// A TTS service. Workers call it from more than one thread. Tests replace it.
pub trait Tts: Sync {
    /// The audio of one line, as MP3.
    fn speak(&self, cfg: &TtsConfig, speaker: &Speaker, text: &str) -> Result<Vec<u8>>;
    /// Stop before the generation if the service does not answer.
    fn check(&self, cfg: &TtsConfig) -> Result<()>;
}

/// Return true if the data starts as an MP3 file: an ID3 tag or the sync bits of an MPEG audio frame.
pub fn is_mp3(data: &[u8]) -> bool {
    data.starts_with(b"ID3") || matches!(data, [0xff, second, ..] if second & 0xe0 == 0xe0)
}

/// A server with the OpenAI-compatible speech endpoint (LocalAI, Kokoro-FastAPI, openedai-speech, ...).
pub struct HttpTts<H: Http + Sync = UreqHttp> {
    http: H,
    key: Option<String>,
}

impl HttpTts {
    /// `key` is the optional API key (`settings::read_tts_key`).
    pub fn new(key: Option<String>) -> Self {
        HttpTts { http: UreqHttp::new(), key }
    }
}

impl<H: Http + Sync> HttpTts<H> {
    fn headers(&self) -> Vec<(String, String)> {
        // `redirect` sends this header again only to the same host
        self.key.iter().map(|key| ("authorization".to_string(), format!("Bearer {key}"))).collect()
    }
}

impl<H: Http + Sync> Tts for HttpTts<H> {
    fn speak(&self, cfg: &TtsConfig, speaker: &Speaker, text: &str) -> Result<Vec<u8>> {
        // the fields of the speaker first: they cannot replace the fields of the OpenAI request
        let mut body = speaker.fields.clone();
        for (field, value) in [("model", &cfg.model), ("voice", &speaker.voice), ("input", &text.to_string())] {
            body.insert(field.into(), value.as_str().into());
        }
        body.insert("response_format".into(), "mp3".into());
        let body = serde_json::Value::Object(body);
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
        if !is_mp3(&audio) {
            bail!("the TTS service did not send MP3. Use a server that supports response_format \"mp3\".");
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

/// The jobs that have no file in the cache.
pub fn uncached<'a>(jobs: &'a IndexMap<Dir, Job>, cache: &'a Path) -> impl Iterator<Item = &'a Job> {
    jobs.values().filter(move |job| !cached(cache, job).is_file())
}

/// Return true if a job has no file in the cache.
pub fn needs_generation(jobs: &IndexMap<Dir, Job>, cache: &Path) -> bool {
    uncached(jobs, cache).next().is_some()
}

/// Write a file in the cache: first a temporary file, then rename it. Thus a stopped run leaves no damaged file.
pub fn write_cached(target: &Path, audio: &[u8]) -> Result<()> {
    let tmp = target.with_extension("tmp");
    fs::write(&tmp, audio).ctx(&tmp)?;
    fs::rename(&tmp, target).ctx(target)
}

/// The voices of the speech requests: job voice -> speaker. A voice that is not in the map is a voice name of
/// the server.
pub type Speakers = HashMap<String, Speaker>;

/// Ask the TTS service for each job, with `cfg.tts.concurrency` workers. This thread writes the answers to the
/// cache. Return the jobs that failed, with the error text.
fn speak_all<'a>(
    jobs: &[&'a Job],
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    speakers: &Speakers,
) -> Vec<(&'a Job, String)> {
    let queue = Mutex::new(jobs.iter().copied());
    let (sender, answers) = mpsc::channel::<(&Job, Result<Vec<u8>>)>();
    let mut failed = Vec::new();
    let mut progress = if jobs.len() > 1 { crate::util::Progress::new("voices", jobs.len()) } else { None };
    std::thread::scope(|scope| {
        for _ in 0..cfg.tts.concurrency.min(jobs.len()) {
            let (sender, queue) = (sender.clone(), &queue);
            scope.spawn(move || {
                loop {
                    let next = queue.lock().map(|mut q| q.next()).unwrap_or(None);
                    let Some(job) = next else { break };
                    let named;
                    let speaker = match speakers.get(&job.voice) {
                        Some(speaker) => speaker,
                        None => {
                            named = Speaker::named(&job.voice);
                            &named
                        }
                    };
                    if sender.send((job, tts.speak(&cfg.tts, speaker, &job.text))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (done, (job, audio)) in answers.into_iter().enumerate() {
            if let Err(err) = audio.and_then(|audio| write_cached(&cached(cache, job), &audio)) {
                log::debug!("voices: {} failed: {err}", job.path.join("/"));
                failed.push((job, err.to_string()));
            }
            match progress.as_mut() {
                Some(bar) => bar.set(done + 1),
                None if (done + 1) % 100 == 0 => log::info!("voices: {}/{}", done + 1, jobs.len()),
                None => {}
            }
        }
    });
    failed
}

/// The texts that a run makes. Each text is one job (the first job with its cache key).
pub struct Selection<'a> {
    /// The number of texts that are not in the cache (before the limit).
    pub texts: usize,
    /// One text for each voice that has no file in the cache. The run tries them first.
    pub probes: Vec<&'a Job>,
    /// The other texts.
    pub rest: Vec<&'a Job>,
}

impl<'a> Selection<'a> {
    pub fn jobs(&self) -> impl Iterator<Item = &'a Job> + '_ {
        self.probes.iter().chain(&self.rest).copied()
    }
}

/// Select the texts that a run makes: the texts that are not in the cache, at most `limit` of `[lines]`. The
/// probes come first, thus a short test run has as many voices as possible.
pub fn select<'a>(jobs: &'a IndexMap<Dir, Job>, cfg: &VoiceConfig, cache: &Path) -> Selection<'a> {
    let mut todo: IndexMap<&str, &Job> = IndexMap::new();
    for job in jobs.values().filter(|job| !cached(cache, job).is_file()) {
        todo.entry(job.key.as_str()).or_insert(job);
    }
    // a voice with a file in the cache works: check only the other voices
    let known: std::collections::HashSet<&str> =
        jobs.values().filter(|job| !todo.contains_key(job.key.as_str())).map(|job| job.voice.as_str()).collect();
    let mut first: IndexMap<&str, &Job> = IndexMap::new();
    for job in todo.values().filter(|job| !known.contains(job.voice.as_str())) {
        first.entry(job.voice.as_str()).or_insert(job);
    }
    let mut probes: Vec<&Job> = first.values().copied().collect();
    let probed: std::collections::HashSet<&str> = probes.iter().map(|p| p.key.as_str()).collect();
    let mut rest: Vec<&Job> = todo.values().copied().filter(|j| !probed.contains(j.key.as_str())).collect();
    let limit = if cfg.lines.limit == 0 { usize::MAX } else { cfg.lines.limit };
    probes.truncate(limit);
    rest.truncate(limit - probes.len());
    Selection { texts: todo.len(), probes, rest }
}

/// The entry of voices.toml that selects the voice of a target: an actor ID, "creature" or "race/sex".
fn config_entry(path: &[String]) -> String {
    match path {
        [first, actor, _] if first == "creature" => format!("creature or {actor}"),
        [race, sex, actor, _] => format!("{actor} ({race}/{sex})"),
        [race, sex, _] => format!("{race}/{sex}"),
        _ => path.join("/"),
    }
}

/// Make the files that are not in the cache. A failed line does not stop the others. Return the targets that
/// failed.
///
/// First, make one file for each voice that has no file in the cache. If the service rejects such a voice, stop
/// before the long run: all lines with that voice would fail. The files that the service made stay in the cache.
pub fn run_jobs(
    jobs: &IndexMap<Dir, Job>,
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    speakers: &Speakers,
) -> Result<Vec<String>> {
    fs::create_dir_all(cache).ctx(cache)?;
    let Selection { texts, probes, rest } = select(jobs, cfg, cache);
    if probes.is_empty() && rest.is_empty() {
        return Ok(Vec::new());
    }
    let chosen: std::collections::HashSet<&str> = probes.iter().chain(&rest).map(|j| j.key.as_str()).collect();
    let files = jobs.values().filter(|job| chosen.contains(job.key.as_str())).count();
    if chosen.len() < texts {
        log::info!(
            "voices: making {} of {texts} texts ({files} files) with {} (limit in [lines])",
            chosen.len(),
            cfg.tts.endpoint
        );
    } else {
        log::info!("voices: making {texts} texts ({files} files) with {}", cfg.tts.endpoint);
    }
    if let Some(job) = probes.first() {
        // one line alone first: an error of the service (not of a voice) then stops the step at once
        log::info!("voices: trying one line for each of {} voices that have no file in the cache", probes.len());
        if let Some((_, err)) = speak_all(&[job], cfg, cache, tts, speakers).pop() {
            bail!(
                "The TTS service did not make the first line ({}, voice {:?}): {err}\nLook at the log of the TTS \
                 service, then run the step again.",
                job.path.join("/"),
                job.voice
            );
        }
    }
    let rejected = speak_all(probes.get(1..).unwrap_or_default(), cfg, cache, tts, speakers);
    if !rejected.is_empty() {
        let lines: Vec<String> = rejected
            .iter()
            .map(|(job, err)| {
                let entries: std::collections::BTreeSet<String> =
                    jobs.values().filter(|j| j.voice == job.voice).map(|j| config_entry(&j.path)).collect();
                let mut entries: Vec<String> = entries.into_iter().collect();
                if entries.len() > 5 {
                    let more = entries.len() - 5;
                    entries.truncate(5);
                    entries.push(format!("{more} more"));
                }
                format!("  {:?} (for {}): {err}", job.voice, entries.join(", "))
            })
            .collect();
        bail!(
            "The TTS service rejects these voices. Set voices that the service knows in voices.toml ([voices], \
             [actors], or 'default'), then run the step again:\n{}",
            lines.join("\n")
        );
    }
    let failed = speak_all(&rest, cfg, cache, tts, speakers);
    let mut by_error: IndexMap<&str, Vec<&Job>> = IndexMap::new();
    for (job, err) in &failed {
        by_error.entry(err.as_str()).or_default().push(job);
    }
    for (err, list) in &by_error {
        log::warn!("voices: {} texts failed (for example {}): {err}", list.len(), list[0].path.join("/"));
    }
    Ok(failed.iter().map(|(job, _)| job.path.join("/")).collect())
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
/// Put the cached files into `out_dir` and remove the files of the last run that are not used now. Return the
/// number of files in `out_dir` and the number of removed files.
pub fn apply(jobs: &IndexMap<Dir, Job>, cache: &Path, out_dir: &Path, manifest_file: &Path) -> Result<(usize, usize)> {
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
    Ok((new.len(), removed))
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
        fn speak(&self, _: &TtsConfig, speaker: &Speaker, text: &str) -> Result<Vec<u8>> {
            let voice = &speaker.voice;
            self.calls.lock().unwrap().push((voice.to_string(), text.to_string()));
            if text.contains("fail") {
                bail!("boom");
            }
            if voice == "bad" {
                bail!("failed to read speaker reference audio: {voice}");
            }
            Ok(text.as_bytes().to_vec())
        }

        fn check(&self, _: &TtsConfig) -> Result<()> {
            Ok(())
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
        let tts = http_tts(Some((200, b"ID3-audio")), Some("secret"));
        assert_eq!(tts.speak(&cfg().tts, &Speaker::named("dunmer-m"), "Hello.").unwrap(), b"ID3-audio");
        let sent = tts.http.sent.lock().unwrap();
        let (method, url, headers, body) = &sent[0];
        assert_eq!((method.as_str(), url.as_str()), ("POST", "http://tts/v1/audio/speech"));
        assert!(headers.contains(&("authorization".to_string(), "Bearer secret".to_string())));
        let expected =
            serde_json::json!({"model": "m", "voice": "dunmer-m", "input": "Hello.", "response_format": "mp3"});
        assert_eq!(body.as_ref(), Some(&expected));
    }

    #[test]
    fn speaker_fields_go_into_the_request() {
        let tts = http_tts(Some((200, b"ID3-audio")), None);
        let mut speaker = Speaker::named("ref");
        speaker.fields.insert("ref_text".into(), "Hello there.".into());
        speaker.fields.insert("model".into(), "not this".into());
        tts.speak(&cfg().tts, &speaker, "Hi.").unwrap();
        let sent = tts.http.sent.lock().unwrap();
        let expected = serde_json::json!(
            {"model": "m", "voice": "ref", "input": "Hi.", "response_format": "mp3", "ref_text": "Hello there."}
        );
        assert_eq!(sent[0].3.as_ref(), Some(&expected));
    }

    #[rstest]
    fn speakers_replace_the_voice_names(dir: TempDir) {
        let jobs = jobs(&[job("1", "a")]);
        let mut job_voice = jobs.clone();
        job_voice[0].voice = "original:nord/m".into();
        let speakers = Speakers::from([("original:nord/m".to_string(), Speaker::named("localai://voice-profiles/1"))]);
        let tts = FakeTts::default();
        run_jobs(&job_voice, &cfg(), dir.path(), &tts, &speakers).unwrap();
        assert_eq!(tts.calls.lock().unwrap()[0].0, "localai://voice-profiles/1");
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
        let err = tts.speak(&cfg().tts, &Speaker::named("v"), "t").unwrap_err().to_string();
        assert!(err.contains("HTTP 500: model not loaded") && !err.contains("secret"), "{err}");
        let without_key = http_tts(Some((200, b"ID3")), None);
        without_key.speak(&cfg().tts, &Speaker::named("v"), "t").unwrap();
        assert!(without_key.http.sent.lock().unwrap()[0].2.iter().all(|(name, _)| name != "authorization"));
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
            crate::util::capture_logs(|| run_jobs(&jobs, &cfg(), dir.path(), &tts, &Speakers::new()).unwrap());
        assert_eq!(failed, ["nord/m/1"]);
        let names: Vec<String> = sorted_dir(dir.path()).iter().map(|p| crate::util::file_name(p)).collect();
        assert_eq!(names, ["k0.mp3", "k2.mp3"]);
        assert!(needs_generation(&jobs, dir.path()));
        tts.calls.lock().unwrap().clear();
        run_jobs(&jobs, &cfg(), dir.path(), &tts, &Speakers::new()).unwrap();
        assert_eq!(tts.calls.lock().unwrap().len(), 1); // the cache has the others
    }

    #[rstest]
    fn a_rejected_voice_stops_before_the_other_lines(dir: TempDir) {
        let mut bad: Vec<Job> = (3..6).map(|n| job(&n.to_string(), &format!("b{n}"))).collect();
        for job in &mut bad {
            job.voice = "bad".into();
            job.path[0] = "argonian".into();
        }
        let jobs = jobs(&[vec![job("0", "t0"), job("1", "t1"), job("2", "t2")], bad].concat());
        let tts = FakeTts::default();
        let err = run_jobs(&jobs, &cfg(), dir.path(), &tts, &Speakers::new()).unwrap_err().to_string();
        assert!(err.contains("\"bad\" (for argonian/m): failed to read speaker reference audio: bad"), "{err}");
        // one line for each voice, and nothing more
        let mut calls = tts.calls.lock().unwrap().clone();
        calls.sort(); // the workers run at the same time
        assert_eq!(calls, [("bad".to_string(), "b3".to_string()), ("v".to_string(), "t0".to_string())]);
        assert!(dir.path().join("k0.mp3").is_file());
    }

    #[rstest]
    fn an_error_on_the_first_line_stops_after_one_request(dir: TempDir) {
        let mut list: Vec<Job> = (0..4).map(|n| job(&n.to_string(), &format!("fail {n}"))).collect();
        list[1].voice = "w".into();
        let tts = FakeTts::default();
        let err = run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &Speakers::new()).unwrap_err().to_string();
        assert!(err.contains("did not make the first line (nord/m/0, voice \"v\"): boom"), "{err}");
        assert_eq!(tts.calls.lock().unwrap().len(), 1);
    }

    #[rstest]
    #[case::none(0, 6)]
    #[case::fewer_than_the_voices(2, 2)]
    #[case::more_than_the_voices(4, 4)]
    fn limit_takes_one_line_of_each_voice_first(dir: TempDir, #[case] limit: usize, #[case] calls: usize) {
        let mut list: Vec<Job> = (0..6).map(|n| job(&n.to_string(), &format!("t{n}"))).collect();
        list[4].voice = "w".into();
        list[5].voice = "x".into();
        let mut cfg = cfg();
        cfg.lines.limit = limit;
        let tts = FakeTts::default();
        run_jobs(&jobs(&list), &cfg, dir.path(), &tts, &Speakers::new()).unwrap();
        let made: Vec<(String, String)> = tts.calls.lock().unwrap().clone();
        assert_eq!(made.len(), calls);
        let voices: std::collections::BTreeSet<&str> = made.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(voices.len(), calls.min(3), "one line of each voice first: {made:?}");
    }

    #[rstest]
    fn the_same_error_gives_one_warning(dir: TempDir) {
        let jobs = jobs(&[job("0", "t0"), job("1", "fail 1"), job("2", "fail 2"), job("3", "fail 3")]);
        let (failed, logs) = crate::util::capture_logs(|| {
            run_jobs(&jobs, &cfg(), dir.path(), &FakeTts::default(), &Speakers::new()).unwrap()
        });
        assert_eq!(failed.len(), 3);
        let warnings: Vec<&String> =
            logs.iter().filter(|(level, _)| *level == log::Level::Warn).map(|(_, l)| l).collect();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("3 texts failed (for example nord/m/1): boom"), "{}", warnings[0]);
    }

    #[rstest]
    #[case::race_sex(&["nord", "m", "1"], "nord/m")]
    #[case::actor(&["nord", "m", "fargoth", "1"], "fargoth (nord/m)")]
    #[case::creature(&["creature", "mudcrab", "1"], "creature or mudcrab")]
    fn config_entry_names_the_setting(#[case] path: &[&str], #[case] expected: &str) {
        let path: Vec<String> = path.iter().map(|p| p.to_string()).collect();
        assert_eq!(config_entry(&path), expected);
    }

    #[rstest]
    fn apply_copies_and_removes_old_files(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        let (a, b) = (job("1", "a"), job("2", "b"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&cache.join("k2.mp3"), b"b");
        let mut same = job("4", "a"); // the same text as `a`: one cache file for two files
        same.key = a.key.clone();
        let missing = job("5", "e"); // no file in the cache
        assert_eq!(apply(&jobs(&[a.clone(), b, same, missing]), &cache, &out, &manifest).unwrap(), (3, 0));
        let base = out.join("Sound/Vo/AIV/nord/m");
        assert!(base.join("1.mp3").is_file() && base.join("2.mp3").is_file());
        let mut escape = job("3", "c");
        escape.path = vec!["..".into(), "..".into(), "..".into(), "x".into()];
        touch(&cache.join("k3.mp3"), b"c");
        let (counts, _) = crate::util::capture_logs(|| apply(&jobs(&[a, escape]), &cache, &out, &manifest).unwrap());
        assert_eq!(counts, (1, 2));
        assert!(!base.join("2.mp3").exists() && !base.join("4.mp3").exists() && !dir.path().join("x.mp3").exists());
        assert_eq!(apply(&jobs(&[]), &cache, &out, &manifest).unwrap(), (0, 1));
        assert!(!out.join("Sound/Vo/AIV/nord").exists());
    }

    #[rstest]
    #[case::id3(b"ID3\x04", true)]
    #[case::frame(b"\xff\xfb\x90", true)]
    #[case::mpeg2_frame(b"\xff\xf3\x40", true)]
    #[case::wav(b"RIFF....WAVE", false)]
    #[case::json(b"{\"error\": 1}", false)]
    #[case::empty(b"", false)]
    fn mp3_detection(#[case] data: &[u8], #[case] expected: bool) {
        assert_eq!(is_mp3(data), expected);
    }

    #[test]
    fn a_wav_answer_is_an_error() {
        let err =
            http_tts(Some((200, b"RIFF....WAVE")), None).speak(&cfg().tts, &Speaker::named("v"), "t").unwrap_err();
        assert!(err.to_string().contains("did not send MP3"), "{err}");
    }

    #[test]
    fn cache_key_changes_with_each_input() {
        let base = cache_key(&cfg(), "v", "t");
        let mut other = cfg();
        other.tts.model = "other".into();
        assert_eq!(base.len(), 64);
        assert!(base != cache_key(&cfg(), "w", "t") && base != cache_key(&cfg(), "v", "u"));
        assert!(base != cache_key(&other, "v", "t"));
    }
}
