//! Generation: the TTS service, the cache and the output directory.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use sha2::{Digest, Sha256};

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Context, Error, Result, file_name, hex, load_json_or_default, safe_join, save_json, sorted_dir};

use super::Dir;
use super::audio;
use super::cloning::Speaker;
use super::config::{Server, TtsConfig, VoiceConfig};
use super::estimate::{Rate, Sample};

/// The largest audio answer for one line.
pub const MAX_AUDIO: u64 = 64 << 20;

/// The number of requests for one line when the connection fails or a proxy answers with a temporary error.
const ATTEMPTS: u32 = 3;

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

/// The TTS servers. Workers call it from more than one thread. Tests replace it.
pub trait Tts: Sync {
    /// The audio of one line from one server, as MP3 (the file of the cache).
    fn speak(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str) -> Result<Vec<u8>>;
    /// An error if the server does not answer.
    fn check(&self, server: &Server) -> Result<()>;
}

/// The API keys of the TTS servers: server name -> key. A server that is not in the map gets no key.
pub type Keys = HashMap<String, String>;

/// Return true if the data starts as an MP3 file: an ID3 tag or the sync bits of an MPEG audio frame.
pub fn is_mp3(data: &[u8]) -> bool {
    data.starts_with(b"ID3") || matches!(data, [0xff, second, ..] if second & 0xe0 == 0xe0)
}

/// The headers that give the key of a server to that server.
pub fn auth_headers(keys: &Keys, server: &Server) -> Vec<(String, String)> {
    // `redirect` sends this header again only to the same host
    keys.get(&server.name).map(|key| ("authorization".to_string(), format!("Bearer {key}"))).into_iter().collect()
}

/// Servers with the OpenAI-compatible speech endpoint (LocalAI, Kokoro-FastAPI, openedai-speech, ...). The client
/// asks for WAV, sets the peak and encodes the MP3 file itself (`audio::encode_line`, ADR-0019).
pub struct HttpTts<H: Http + Sync = UreqHttp> {
    http: H,
    keys: Keys,
    /// The wait before the next request for a line. Tests do not wait.
    sleep: fn(Duration),
    /// The servers that did not accept `response_format` "wav": the client asks them for MP3.
    mp3_only: Mutex<HashSet<String>>,
}

impl HttpTts {
    /// `keys`: the optional API key of each server (`settings::read_tts_keys`).
    pub fn new(keys: Keys) -> Self {
        HttpTts { http: UreqHttp::new(), keys, sleep: std::thread::sleep, mp3_only: Mutex::default() }
    }
}

/// The result of one request for a line. `Retry`: the connection failed, or a proxy answered with a temporary
/// error. Another request can make the line. `Rejected`: the server did not accept the request (HTTP 400, 415 or
/// 422), possibly because of the format.
enum Attempt {
    Done(Result<Vec<u8>>),
    Retry(Error),
    Rejected(Error),
}

impl<H: Http + Sync> HttpTts<H> {
    /// One request for a line.
    fn attempt(&self, request: Request) -> Attempt {
        let response = match self.http.send(request) {
            Ok(response) => response,
            Err(err) => return Attempt::Retry(err),
        };
        let status = response.status;
        let mut audio = Vec::new();
        if let Err(err) = response.body.take(MAX_AUDIO + 1).read_to_end(&mut audio) {
            return Attempt::Retry(Error::new(format!("the TTS service did not send all of the audio: {err}")));
        }
        if status >= 400 {
            let answer: String = String::from_utf8_lossy(&audio).chars().take(200).collect();
            let err = Error::new(format!("the TTS service answered with HTTP {status}: {}", answer.trim()));
            // 500 is an error of the line (for example a bad voice). The others come from a proxy or a full server.
            return match status {
                429 | 502..=504 => Attempt::Retry(err),
                400 | 415 | 422 => Attempt::Rejected(err),
                _ => Attempt::Done(Err(err)),
            };
        }
        if audio.len() as u64 > MAX_AUDIO {
            return Attempt::Done(Err(Error::new(format!(
                "the audio of one line is larger than {} MiB",
                MAX_AUDIO >> 20
            ))));
        }
        if !audio::is_wav(&audio) && !is_mp3(&audio) {
            return Attempt::Done(Err(Error::new(
                "the TTS service did not send WAV or MP3. Use a server that supports response_format \"wav\" or \"mp3\".",
            )));
        }
        Attempt::Done(Ok(audio))
    }

    /// The requests for a line in the format `format` ("wav" or "mp3"). The result is `Done` or `Rejected`.
    fn post(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str, format: &str) -> Attempt {
        // the fields of the speaker first: they cannot replace the fields of the OpenAI request
        let mut body = speaker.fields.clone();
        for (field, value) in [("model", cfg.model.as_str()), ("voice", &speaker.voice), ("input", text)] {
            body.insert(field.into(), value.into());
        }
        body.insert("response_format".into(), format.into());
        if let Some(language) = &cfg.language {
            body.insert("language".into(), language.as_str().into());
        }
        let body = serde_json::Value::Object(body).to_string().into_bytes();
        let mut headers = auth_headers(&self.keys, server);
        headers.push(("content-type".into(), "application/json".into()));
        let mut attempt = 1;
        loop {
            let request = Request {
                method: "POST".into(),
                url: format!("{}/audio/speech", server.endpoint),
                headers: headers.clone(),
                body: Body::Bytes(body.clone()),
                timeout: Duration::from_secs(cfg.timeout),
            };
            let err = match self.attempt(request) {
                Attempt::Retry(err) => err,
                done => return done,
            };
            if attempt == ATTEMPTS || self.check(server).is_err() {
                return Attempt::Done(Err(err));
            }
            log::debug!("voices: request {attempt} of {ATTEMPTS} to the TTS server {} failed: {err}", server.name);
            (self.sleep)(Duration::from_secs(2 * u64::from(attempt)));
            attempt += 1;
        }
    }
}

impl<H: Http + Sync> Tts for HttpTts<H> {
    /// Send the request again when the connection fails or a proxy answers with HTTP 429, 502, 503 or 504, but
    /// only while the server answers `check`: `work` stops using a server that does not answer.
    ///
    /// The client asks for WAV. If the server rejects the request, the client asks for MP3 one time. If the MP3
    /// request is good, the client asks that server only for MP3 from then on.
    fn speak(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str) -> Result<Vec<u8>> {
        let wav = !self.mp3_only.lock().unwrap().contains(&server.name);
        let answer = match self.post(cfg, server, speaker, text, if wav { "wav" } else { "mp3" }) {
            Attempt::Rejected(err) if wav => match self.post(cfg, server, speaker, text, "mp3") {
                Attempt::Done(Ok(answer)) => {
                    if self.mp3_only.lock().unwrap().insert(server.name.clone()) {
                        log::info!("voices: the TTS server {} does not send WAV. mwpipe asks it for MP3.", server.name);
                    }
                    answer
                }
                _ => return Err(err),
            },
            Attempt::Done(result) => result?,
            Attempt::Rejected(err) | Attempt::Retry(err) => return Err(err),
        };
        audio::encode_line(&answer)
    }

    fn check(&self, server: &Server) -> Result<()> {
        let request = Request {
            method: "GET".into(),
            url: format!("{}/models", server.endpoint),
            headers: auth_headers(&self.keys, server),
            body: Body::Empty,
            timeout: Duration::from_secs(30),
        };
        // Any HTTP answer is good: the server runs. Not every server has /models.
        match self.http.send(request) {
            Ok(_) => Ok(()),
            Err(err) => bail!("The TTS server {} at {} does not answer: {err}", server.name, server.endpoint),
        }
    }
}

/// Return true if `name` is the name of a file in the cache: 64 lower-case hex digits and `.mp3`.
pub fn is_cache_name(name: &str) -> bool {
    name.strip_suffix(".mp3")
        .is_some_and(|key| key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

pub fn cached(cache: &Path, job: &Job) -> std::path::PathBuf {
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

/// A server that answered, with its speakers (each server has its own voice profiles).
#[derive(Debug, Clone)]
pub struct Backend {
    pub server: Server,
    pub speakers: Speakers,
}

/// The error of a job that no server made, because all servers stopped answering.
const NO_SERVER: &str = "no TTS server answers";

/// The jobs of `speak_all` that no worker took, the number of jobs that workers make now, and whether the run
/// stopped.
struct Queue<'a> {
    state: Mutex<(VecDeque<&'a Job>, usize, bool)>,
    changed: Condvar,
}

impl<'a> Queue<'a> {
    /// The next job. Wait while the queue is empty and other workers make jobs: a job can come back. `None`
    /// when no jobs are left.
    fn take(&self) -> Option<&'a Job> {
        let mut state = self.state.lock().ok()?;
        loop {
            if state.2 {
                return None;
            }
            if let Some(job) = state.0.pop_front() {
                state.1 += 1;
                return Some(job);
            }
            if state.1 == 0 {
                return None;
            }
            state = self.changed.wait(state).ok()?;
        }
    }

    /// A worker stopped with a job: `back` puts the job into the queue again.
    fn finish(&self, back: Option<&'a Job>) {
        if let Ok(mut state) = self.state.lock() {
            state.1 -= 1;
            state.0.extend(back);
        }
        self.changed.notify_all();
    }

    /// Give no more jobs to the workers.
    fn stop(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.2 = true;
        }
        self.changed.notify_all();
    }
}

/// Ask the TTS servers for each job, with `concurrency` workers for each server. The workers take the jobs from
/// one queue, thus a fast server makes more jobs. If a job fails and its server then does not answer, the job goes
/// back to the queue and the workers of that server stop. This thread writes the answers to the cache. Return the
/// jobs that failed, with the error text, and the time of each text that the service made. If a file cannot be
/// written to the cache, stop at once: all other files would fail too, after the work of the service.
fn speak_all<'a>(
    jobs: &[&'a Job],
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    backends: &[Backend],
) -> Result<Spoken<'a>> {
    let queue = Queue { state: Mutex::new((jobs.iter().copied().collect(), 0, false)), changed: Condvar::new() };
    let (sender, answers) = mpsc::channel::<Answer>();
    let mut failed = Vec::new();
    let mut samples = Vec::new();
    let mut progress = if jobs.len() > 1 { crate::util::Progress::new("voices", jobs.len()) } else { None };
    let mut done = 0;
    let mut write_error = None;
    std::thread::scope(|scope| {
        for backend in backends {
            for _ in 0..backend.server.concurrency.min(jobs.len()) {
                let (sender, queue) = (sender.clone(), &queue);
                scope.spawn(move || work(queue, &sender, cfg, tts, backend));
            }
        }
        drop(sender);
        for (job, audio, time) in answers {
            done += 1;
            match audio.map(|audio| write_cached(&cached(cache, job), &audio)) {
                Ok(Ok(())) => samples.push(Sample { chars: job.text.chars().count(), seconds: time.as_secs_f64() }),
                Ok(Err(err)) => {
                    write_error = Some(err);
                    queue.stop();
                    break; // the workers stop when they cannot send an answer
                }
                Err(err) => {
                    log::debug!("voices: {} failed: {err}", job.path.join("/"));
                    failed.push((job, err.to_string()));
                }
            }
            match progress.as_mut() {
                Some(bar) => bar.set(done),
                None if done % 100 == 0 => log::info!("voices: {done}/{}", jobs.len()),
                None => {}
            }
        }
    });
    if let Some(err) = write_error {
        bail!(
            "The TTS service made a line, but mwpipe cannot write it to the cache. mwpipe stops, because all other \
             lines would fail too: {err}"
        );
    }
    // the jobs that are in the queue now: all servers stopped
    let left = queue.state.into_inner().map(|state| state.0).unwrap_or_default();
    failed.extend(left.into_iter().map(|job| (job, NO_SERVER.to_string())));
    Ok((failed, samples))
}

/// The result of `speak_all`: the jobs that failed, with the error text, and the time of each text.
type Spoken<'a> = (Vec<(&'a Job, String)>, Vec<Sample>);

/// The answer of a worker: the job, the audio and the time of the request.
type Answer<'a> = (&'a Job, Result<Vec<u8>>, Duration);

/// One worker of `speak_all`: make the jobs of the queue on one server.
fn work<'a>(queue: &Queue<'a>, sender: &mpsc::Sender<Answer<'a>>, cfg: &VoiceConfig, tts: &dyn Tts, backend: &Backend) {
    let server = &backend.server;
    while let Some(job) = queue.take() {
        let named;
        let speaker = match backend.speakers.get(&job.voice) {
            Some(speaker) => speaker,
            None => {
                named = Speaker::named(&job.voice);
                &named
            }
        };
        let start = Instant::now();
        let audio = tts.speak(&cfg.tts, server, speaker, &job.text);
        let time = start.elapsed();
        if audio.is_err()
            && let Err(down) = tts.check(server)
        {
            // the server failed, not the line: another server makes it
            log::warn!("voices: mwpipe stops using the TTS server {}: {down}", server.name);
            queue.finish(Some(job));
            break;
        }
        let sent = sender.send((job, audio, time));
        queue.finish(None);
        if sent.is_err() {
            break;
        }
    }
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

    /// The texts that the run makes and the number of files that they give, for example "12 texts (15 files)"
    /// or "5 of 12 texts (6 files, limit in [lines])".
    pub fn describe(&self, jobs: &IndexMap<Dir, Job>) -> String {
        let chosen: std::collections::HashSet<&str> = self.jobs().map(|j| j.key.as_str()).collect();
        let files = jobs.values().filter(|job| chosen.contains(job.key.as_str())).count();
        match chosen.len() {
            n if n < self.texts => format!("{n} of {} texts ({files} files, limit in [lines])", self.texts),
            n => format!("{n} texts ({files} files)"),
        }
    }
}

/// The texts that are not in the cache: the first job of each cache key, in the order of the jobs.
pub fn pending<'a>(jobs: &'a IndexMap<Dir, Job>, cache: &Path) -> IndexMap<&'a str, &'a Job> {
    let mut todo: IndexMap<&str, &Job> = IndexMap::new();
    for job in jobs.values().filter(|job| !cached(cache, job).is_file()) {
        todo.entry(job.key.as_str()).or_insert(job);
    }
    todo
}

/// Select the texts that a run makes: the texts that are not in the cache, at most `limit` of `[lines]`. The
/// probes come first, thus a short test run has as many voices as possible. With a limit, the other texts are
/// a sample from all parts of the load order (each n-th text), thus the run measures a typical rate.
pub fn select<'a>(jobs: &'a IndexMap<Dir, Job>, cfg: &VoiceConfig, cache: &Path) -> Selection<'a> {
    let todo = pending(jobs, cache);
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
    let wanted = limit - probes.len();
    if wanted < rest.len() {
        rest = (0..wanted).map(|i| rest[i * rest.len() / wanted]).collect();
    }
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

/// The servers for the log: "name (endpoint)", joined.
fn names(backends: &[Backend]) -> String {
    backends.iter().map(|b| format!("{} ({})", b.server.name, b.server.endpoint)).collect::<Vec<_>>().join(", ")
}

/// Make the files that are not in the cache. A failed line does not stop the others. Return the targets that
/// failed, and the rate of the run (`estimate::Rate`, without the first line: the server can load the model then).
///
/// First, make one file for each voice that has no file in the cache. If the service rejects such a voice, stop
/// before the long run: all lines with that voice would fail. The files that the service made stay in the cache.
pub fn run_jobs(
    jobs: &IndexMap<Dir, Job>,
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    backends: &[Backend],
) -> Result<(Vec<String>, Option<Rate>)> {
    fs::create_dir_all(cache).ctx(cache)?;
    let selection = select(jobs, cfg, cache);
    if selection.jobs().next().is_none() {
        return Ok((Vec::new(), None));
    }
    log::info!("voices: making {} with {}", selection.describe(jobs), names(backends));
    let Selection { probes, rest, .. } = selection;
    if let Some(job) = probes.first() {
        // one line alone first: an error of the service (not of a voice) then stops the step at once
        log::info!("voices: trying one line for each of {} voices that have no file in the cache", probes.len());
        if let Some((_, err)) = speak_all(&[job], cfg, cache, tts, backends)?.0.pop() {
            bail!(
                "The TTS service did not make the first line ({}, voice {:?}): {err}\nLook at the log of the TTS \
                 service, then run the step again.",
                job.path.join("/"),
                job.voice
            );
        }
    }
    let start = Instant::now();
    let (rejected, mut samples) = speak_all(probes.get(1..).unwrap_or_default(), cfg, cache, tts, backends)?;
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
    let (failed, more) = speak_all(&rest, cfg, cache, tts, backends)?;
    samples.extend(more);
    let servers = backends.iter().map(|b| b.server.name.clone()).collect();
    let rate = Rate::measure(&samples, start.elapsed().as_secs_f64(), &cfg.tts.model, servers);
    let mut by_error: IndexMap<&str, Vec<&Job>> = IndexMap::new();
    for (job, err) in &failed {
        by_error.entry(err.as_str()).or_default().push(job);
    }
    for (err, list) in &by_error {
        log::warn!("voices: {} texts failed (for example {}): {err}", list.len(), list[0].path.join("/"));
    }
    Ok((failed.iter().map(|(job, _)| job.path.join("/")).collect(), rate))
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

/// The path of the voice files below the output directory of a source.
const AIV: [&str; 3] = ["Sound", "Vo", "AIV"];

/// The end of the name of the output directory of a source (`Morrowind.esm.voices`). The plugin name alone is not
/// a good name: plox and gocoverify take a data= directory with the extension of a plugin for a plugin.
const DIR_SUFFIX: &str = ".voices";

/// The output directory of a source below `root`, or None if `source` is not one plain file name. The name comes
/// from a plugin file: the directory must stay below `root`.
pub fn source_dir(root: &Path, source: &str) -> Option<PathBuf> {
    let plain = !source.is_empty() && source != "." && source != ".." && !source.contains(['/', '\\']);
    plain.then(|| root.join(format!("{source}{DIR_SUFFIX}")))
}

/// The data directories of the voices step below `root`, sorted: one for each source that has files. Up to
/// mwpipe 1.8, `root` itself had the files (`root/Sound`): then `root` is the first entry.
pub fn output_dirs(root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for child in sorted_dir(root).into_iter().filter(|c| c.is_dir()) {
        let name = file_name(&child);
        if name.eq_ignore_ascii_case(AIV[0]) {
            dirs.insert(0, root.to_path_buf());
        } else if name.ends_with(DIR_SUFFIX) {
            dirs.push(child);
        }
    }
    dirs
}

/// Up to mwpipe 1.11, the output directory of a source had the name of the source (`Morrowind.esm`). Give these
/// directories the name of `source_dir`. The manifest records the sources, thus it stays the same.
pub fn rename_old_dirs(root: &Path) -> Result<()> {
    for child in sorted_dir(root).into_iter().filter(|c| c.is_dir()) {
        let name = file_name(&child);
        if name.eq_ignore_ascii_case(AIV[0]) || name.ends_with(DIR_SUFFIX) || !child.join(AIV[0]).is_dir() {
            continue;
        }
        let Some(new) = source_dir(root, &name) else { continue };
        if new.exists() {
            log::warn!("voices: not moving {} to {}: the directory exists", child.display(), new.display());
            continue;
        }
        log::info!("voices: moving {} to {}", child.display(), new.display());
        fs::rename(&child, &new).ctx(&new)?;
    }
    Ok(())
}

/// The file of a manifest entry `<source>/Sound/Vo/AIV/<directory>/<info id>.mp3`: see `target_path`. Up to mwpipe
/// 1.8, the entries had no source and were below `root/Sound/Vo/AIV`.
fn manifest_file_path(root: &Path, rel: &str) -> Result<PathBuf> {
    let parts: Vec<&str> = rel.splitn(5, '/').collect();
    match parts.as_slice() {
        [source, sound, vo, aiv, rest]
            if [*sound, *vo, *aiv].iter().zip(AIV).all(|(a, b)| a.eq_ignore_ascii_case(b)) =>
        {
            target_path(root, source, &[rest.trim_end_matches(".mp3").to_string()])
        }
        _ => safe_join(&root.join(AIV.join("/")), rel),
    }
}

/// The file of a job below `root`: `<source>.voices/Sound/Vo/AIV/<directory>/<info id>.mp3`.
fn target_path(root: &Path, source: &str, path: &[String]) -> Result<PathBuf> {
    match source_dir(root, source) {
        Some(dir) => safe_join(&dir.join(AIV.join("/")), &format!("{}.mp3", path.join("/"))),
        None => bail!("The source is not one file name: {source:?}"),
    }
}

/// Put the cached files into one data directory for each source below `root`
/// (`<root>/<source>.voices/Sound/Vo/AIV/...`). Remove the files of the last run that are not used now. The manifest
/// (file below `root` -> cache key) records the files of the step. Return the number of files below `root` and
/// the number of removed files.
pub fn apply(jobs: &IndexMap<Dir, Job>, cache: &Path, root: &Path, manifest_file: &Path) -> Result<(usize, usize)> {
    rename_old_dirs(root)?;
    let old: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut new = BTreeMap::new();
    for (path, job) in jobs {
        let source = cached(cache, job);
        if !source.is_file() {
            continue;
        }
        let rel = format!("{}/{}/{}.mp3", job.source, AIV.join("/"), path.join("/"));
        // the IDs and the plugin names come from plugins: keep the file inside its directory
        let target = match target_path(root, &job.source, path) {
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
        if manifest_file_path(root, rel).is_ok_and(|target| fs::remove_file(target).is_ok()) {
            removed += 1;
        }
    }
    remove_empty_dirs(root);
    save_json(manifest_file, &new)?;
    Ok((new.len(), removed))
}

/// Copy the cache files with the keys `keys` again to their files in the manifest. `apply` copies a file only
/// when its key changes, thus a changed cache file needs this. Return the number of copied files.
pub fn copy_again(cache: &Path, root: &Path, manifest_file: &Path, keys: &HashSet<String>) -> Result<usize> {
    let manifest: BTreeMap<String, String> = load_json_or_default(manifest_file)?;
    let mut copied = 0;
    for (rel, key) in manifest.iter().filter(|(_, key)| keys.contains(*key)) {
        let (Ok(target), source) = (manifest_file_path(root, rel), cache.join(format!("{key}.mp3"))) else { continue };
        if target.is_file() && source.is_file() {
            fs::copy(&source, &target).ctx(&target)?;
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::nexus::Response;
    use crate::testutil::{dir, touch};
    use crate::util::Error;
    use crate::voices::estimate::MIN_SAMPLES;
    use rstest::rstest;
    use serde_json::Value;
    use tempfile::TempDir;

    /// A TTS service that gives the text as audio and records the calls. "fail" in a text gives an error.
    #[derive(Default)]
    pub struct FakeTts {
        pub calls: Mutex<Vec<(String, String)>>,
        /// The server of each call.
        pub servers: Mutex<Vec<String>>,
        /// The servers that do not answer.
        pub down: std::collections::HashSet<String>,
    }

    impl Tts for FakeTts {
        fn speak(&self, _: &TtsConfig, server: &Server, speaker: &Speaker, text: &str) -> Result<Vec<u8>> {
            if self.down.contains(&server.name) {
                bail!("connection refused");
            }
            let voice = &speaker.voice;
            // one lock for both lists: the entries of one call have the same index
            let mut calls = self.calls.lock().unwrap();
            self.servers.lock().unwrap().push(server.name.clone());
            calls.push((voice.to_string(), text.to_string()));
            drop(calls);
            if text.contains("fail") {
                bail!("boom");
            }
            if voice == "bad" {
                bail!("failed to read speaker reference audio: {voice}");
            }
            Ok(text.as_bytes().to_vec())
        }

        fn check(&self, server: &Server) -> Result<()> {
            if self.down.contains(&server.name) {
                bail!("The TTS server {} does not answer", server.name);
            }
            Ok(())
        }
    }

    /// A request: (method, url, headers, JSON body).
    type Sent = (String, String, Vec<(String, String)>, Option<Value>);

    /// The answer of `FakeHttp`: a status and a body, or `None` for a failed connection. Status 0: the connection
    /// fails while the client reads the body.
    type FakeAnswer = Option<(u16, Vec<u8>)>;

    /// An `Http` that answers with one status and body, and records the requests. The POST requests get the
    /// answers of `script` first.
    struct FakeHttp {
        answer: FakeAnswer,
        script: Mutex<VecDeque<FakeAnswer>>,
        sent: Mutex<Vec<Sent>>,
    }

    impl FakeHttp {
        fn new(answer: FakeAnswer) -> Self {
            FakeHttp { answer, script: Mutex::default(), sent: Mutex::default() }
        }
    }

    /// A body that fails after the first bytes, as a connection that the peer closes.
    struct Broken(bool);

    impl Read for Broken {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if std::mem::replace(&mut self.0, true) {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "peer closed connection"));
            }
            buf[..3].copy_from_slice(b"ID3");
            Ok(3)
        }
    }

    impl Http for FakeHttp {
        fn send(&self, request: Request) -> Result<Response> {
            let body = match &request.body {
                Body::Bytes(b) => serde_json::from_slice(b).ok(),
                _ => None,
            };
            let scripted = if request.method == "POST" { self.script.lock().unwrap().pop_front() } else { None };
            self.sent.lock().unwrap().push((request.method, request.url, request.headers, body));
            match scripted.unwrap_or_else(|| self.answer.clone()) {
                None => Err(Error::new("connection refused")),
                Some((0, _)) => Ok(Response { status: 200, body: Box::new(Broken(false)) }),
                Some((status, bytes)) => Ok(Response { status, body: Box::new(std::io::Cursor::new(bytes)) }),
            }
        }
    }

    fn fake_tts(http: FakeHttp, keys: Keys) -> HttpTts<FakeHttp> {
        HttpTts { http, keys, sleep: |_| {}, mp3_only: Mutex::default() }
    }

    /// The WAV answer of a server: 0.2 s of a quiet tone at 24 kHz.
    fn wav_answer() -> Vec<u8> {
        let samples = (0..4800).map(|i| (i as f32 / 10.0).sin() * 0.1).collect();
        audio::wav(&audio::Pcm { rate: 24_000, samples })
    }

    /// The `response_format` of each POST request.
    fn formats(tts: &HttpTts<FakeHttp>) -> Vec<String> {
        let sent = tts.http.sent.lock().unwrap();
        sent.iter().filter_map(|s| Some(s.3.as_ref()?["response_format"].as_str()?.to_string())).collect()
    }

    /// The peak of an MP3 file of `speak`.
    fn peak(mp3: &[u8]) -> f32 {
        assert!(is_mp3(mp3));
        audio::decode_mp3(mp3).unwrap().samples.iter().fold(0f32, |m, s| m.max(s.abs()))
    }

    fn http_tts(answer: Option<(u16, &[u8])>, key: Option<&str>) -> HttpTts<FakeHttp> {
        let http = FakeHttp::new(answer.map(|(s, b)| (s, b.to_vec())));
        fake_tts(http, key.map(|k| ("tts".to_string(), k.to_string())).into_iter().collect())
    }

    fn cfg() -> VoiceConfig {
        VoiceConfig::parse("[tts]\nendpoint = \"http://tts/v1\"\nmodel = \"m\"\n").unwrap()
    }

    /// The first server of `cfg`.
    fn first() -> Server {
        cfg().tts.servers[0].clone()
    }

    /// The first server of `cfg`, with no speakers.
    fn one() -> Vec<Backend> {
        vec![Backend { server: first(), speakers: Speakers::new() }]
    }

    #[test]
    fn speak_posts_the_openai_request() {
        let tts = http_tts(Some((200, &wav_answer())), Some("secret"));
        let mp3 = tts.speak(&cfg().tts, &first(), &Speaker::named("dunmer-m"), "Hello.").unwrap();
        assert!((0.85..0.95).contains(&peak(&mp3)), "{}", peak(&mp3));
        let sent = tts.http.sent.lock().unwrap();
        let (method, url, headers, body) = &sent[0];
        assert_eq!((method.as_str(), url.as_str()), ("POST", "http://tts/v1/audio/speech"));
        assert!(headers.contains(&("authorization".to_string(), "Bearer secret".to_string())));
        let expected =
            serde_json::json!({"model": "m", "voice": "dunmer-m", "input": "Hello.", "response_format": "wav"});
        assert_eq!(body.as_ref(), Some(&expected));
    }

    #[test]
    fn speaker_fields_go_into_the_request() {
        let tts = http_tts(Some((200, &wav_answer())), None);
        let mut speaker = Speaker::named("ref");
        speaker.fields.insert("ref_text".into(), "Hello there.".into());
        speaker.fields.insert("model".into(), "not this".into());
        tts.speak(&cfg().tts, &first(), &speaker, "Hi.").unwrap();
        let sent = tts.http.sent.lock().unwrap();
        let expected = serde_json::json!(
            {"model": "m", "voice": "ref", "input": "Hi.", "response_format": "wav", "ref_text": "Hello there."}
        );
        assert_eq!(sent[0].3.as_ref(), Some(&expected));
    }

    #[rstest]
    #[case::not_set(None, None, None)]
    #[case::set(Some("en"), None, Some("en"))]
    #[case::only_the_speaker(None, Some("fr"), Some("fr"))]
    #[case::before_the_speaker(Some("en"), Some("fr"), Some("en"))]
    fn the_request_has_the_language(
        #[case] setting: Option<&str>,
        #[case] field: Option<&str>,
        #[case] expected: Option<&str>,
    ) {
        let tts = http_tts(Some((200, &wav_answer())), None);
        let mut cfg = cfg().tts;
        cfg.language = setting.map(String::from);
        let mut speaker = Speaker::named("ref");
        speaker.fields.extend(field.map(|f| ("language".to_string(), f.into())));
        tts.speak(&cfg, &first(), &speaker, "Hi.").unwrap();
        let sent = tts.http.sent.lock().unwrap();
        assert_eq!(sent[0].3.as_ref().unwrap().get("language").and_then(|l| l.as_str()), expected);
    }

    #[rstest]
    fn speakers_replace_the_voice_names(dir: TempDir) {
        let jobs = jobs(&[job("1", "a")]);
        let mut job_voice = jobs.clone();
        job_voice[0].voice = "original:nord/m".into();
        let speakers = Speakers::from([("original:nord/m".to_string(), Speaker::named("localai://voice-profiles/1"))]);
        let tts = FakeTts::default();
        let backends = [Backend { server: first(), speakers }];
        run_jobs(&job_voice, &cfg(), dir.path(), &tts, &backends).unwrap();
        assert_eq!(tts.calls.lock().unwrap()[0].0, "localai://voice-profiles/1");
    }

    /// Two servers: "tts" (the first server of `cfg`) and "b". Each server has its own profile of the voice "v".
    fn two(concurrency: usize) -> Vec<Backend> {
        ["tts", "b"]
            .iter()
            .map(|name| Backend {
                server: Server { name: name.to_string(), endpoint: format!("http://{name}/v1"), concurrency },
                speakers: Speakers::from([("v".to_string(), Speaker::named(&format!("{name}-profile")))]),
            })
            .collect()
    }

    #[rstest]
    #[case::one_worker_each(1)]
    #[case::two_workers_each(2)]
    fn servers_share_the_jobs_with_their_own_speakers(dir: TempDir, #[case] concurrency: usize) {
        let list: Vec<Job> = (0..20).map(|i| job(&i.to_string(), &format!("t{i}"))).collect();
        let tts = FakeTts::default();
        let failed = run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(concurrency)).unwrap().0;
        assert!(failed.is_empty());
        assert_eq!(sorted_dir(dir.path()).len(), 20);
        let servers = tts.servers.lock().unwrap().clone();
        let calls = tts.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 20);
        for (server, (voice, _)) in servers.iter().zip(&calls) {
            assert_eq!(voice, &format!("{server}-profile"));
        }
    }

    #[rstest]
    #[case::first_down(&["tts"], "b")]
    #[case::second_down(&["b"], "tts")]
    fn a_server_that_stops_gives_its_jobs_to_the_others(dir: TempDir, #[case] down: &[&str], #[case] working: &str) {
        let list: Vec<Job> = (0..6).map(|i| job(&i.to_string(), &format!("t{i}"))).collect();
        let tts = FakeTts { down: down.iter().map(ToString::to_string).collect(), ..FakeTts::default() };
        let (failed, _) =
            crate::util::capture_logs(|| run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(1)).unwrap().0);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(sorted_dir(dir.path()).len(), 6);
        assert!(tts.servers.lock().unwrap().iter().all(|s| s == working));
    }

    #[rstest]
    fn no_server_left_stops_the_step(dir: TempDir) {
        let list = [job("0", "t0"), job("1", "t1")];
        let tts = FakeTts { down: ["tts", "b"].iter().map(ToString::to_string).collect(), ..FakeTts::default() };
        let (result, _) = crate::util::capture_logs(|| run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(1)));
        let err = result.unwrap_err().to_string();
        assert!(err.contains(NO_SERVER), "{err}");
        assert!(sorted_dir(dir.path()).is_empty());
    }

    #[test]
    fn each_server_gets_only_its_own_key() {
        let http = FakeHttp::new(Some((200, wav_answer())));
        let tts = fake_tts(http, Keys::from([("b".to_string(), "key-b".to_string())]));
        for backend in two(1) {
            tts.speak(&cfg().tts, &backend.server, &Speaker::named("v"), "t").unwrap();
        }
        let sent = tts.http.sent.lock().unwrap();
        let auth = |i: usize| sent[i].2.iter().find(|(n, _)| n == "authorization").map(|(_, v)| v.clone());
        assert_eq!((sent[0].1.as_str(), auth(0)), ("http://tts/v1/audio/speech", None));
        assert_eq!((sent[1].1.as_str(), auth(1)), ("http://b/v1/audio/speech", Some("Bearer key-b".to_string())));
    }

    #[rstest]
    #[case::ok(Some((200, &b""[..])), None, true)]
    #[case::no_models_endpoint(Some((404, &b""[..])), None, true)]
    #[case::down(None, None, false)]
    fn check_needs_an_answer(#[case] answer: Option<(u16, &[u8])>, #[case] key: Option<&str>, #[case] ok: bool) {
        assert_eq!(http_tts(answer, key).check(&first()).is_ok(), ok);
    }

    #[test]
    fn an_error_status_is_an_error_without_the_key() {
        let tts = http_tts(Some((500, b"model not loaded")), Some("secret"));
        let err = tts.speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap_err().to_string();
        assert!(err.contains("HTTP 500: model not loaded") && !err.contains("secret"), "{err}");
        let without_key = http_tts(Some((200, &wav_answer())), None);
        without_key.speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap();
        assert!(without_key.http.sent.lock().unwrap()[0].2.iter().all(|(name, _)| name != "authorization"));
    }

    #[rstest]
    #[case::connection_fails_once(&[None], true, true, 2)]
    #[case::body_breaks_once(&[Some(0)], true, true, 2)]
    #[case::proxy_errors(&[Some(502), Some(503)], true, true, 3)]
    #[case::too_many_requests(&[Some(429)], true, true, 2)]
    #[case::always_fails(&[Some(504), Some(504), Some(504)], true, false, 3)]
    #[case::server_error_is_not_sent_again(&[Some(500)], true, false, 1)]
    #[case::bad_request_asks_for_mp3(&[Some(400)], true, true, 2)]
    #[case::unsupported_format_asks_for_mp3(&[Some(415)], true, true, 2)]
    #[case::bad_request_for_both_formats(&[Some(400), Some(400)], true, false, 2)]
    #[case::server_down(&[None], false, false, 1)]
    fn speak_sends_again_after_temporary_errors(
        #[case] script: &[Option<u16>],
        #[case] server_answers: bool,
        #[case] ok: bool,
        #[case] posts: usize,
    ) {
        // `answer`: the answer to `check`, and to the requests after the script
        let http = FakeHttp::new(server_answers.then(wav_answer).map(|wav| (200, wav)));
        http.script.lock().unwrap().extend(script.iter().map(|status| status.map(|s| (s, b"busy".to_vec()))));
        let tts = fake_tts(http, Keys::new());
        let result = tts.speak(&cfg().tts, &first(), &Speaker::named("v"), "t");
        assert_eq!(result.is_ok(), ok, "{result:?}");
        let sent = tts.http.sent.lock().unwrap();
        assert_eq!(sent.iter().filter(|s| s.0 == "POST").count(), posts);
    }

    fn job(id: &str, text: &str) -> Job {
        Job {
            path: vec!["nord".into(), "m".into(), id.into()],
            voice: "v".into(),
            text: text.into(),
            key: format!("k{id}"),
            source: "Mod.esp".into(),
        }
    }

    fn jobs(list: &[Job]) -> IndexMap<Dir, Job> {
        list.iter().map(|j| (j.path.clone(), j.clone())).collect()
    }

    #[rstest]
    fn failures_are_reported_and_the_others_continue(dir: TempDir) {
        let jobs = jobs(&[job("0", "t0"), job("1", "fail"), job("2", "t2")]);
        let tts = FakeTts::default();
        let (failed, _) = crate::util::capture_logs(|| run_jobs(&jobs, &cfg(), dir.path(), &tts, &one()).unwrap().0);
        assert_eq!(failed, ["nord/m/1"]);
        let names: Vec<String> = sorted_dir(dir.path()).iter().map(|p| crate::util::file_name(p)).collect();
        assert_eq!(names, ["k0.mp3", "k2.mp3"]);
        assert!(needs_generation(&jobs, dir.path()));
        tts.calls.lock().unwrap().clear();
        run_jobs(&jobs, &cfg(), dir.path(), &tts, &one()).unwrap();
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
        let err = run_jobs(&jobs, &cfg(), dir.path(), &tts, &one()).unwrap_err().to_string();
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
        let err = run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &one()).unwrap_err().to_string();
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
        run_jobs(&jobs(&list), &cfg, dir.path(), &tts, &one()).unwrap();
        let made: Vec<(String, String)> = tts.calls.lock().unwrap().clone();
        assert_eq!(made.len(), calls);
        let voices: std::collections::BTreeSet<&str> = made.iter().map(|(v, _)| v.as_str()).collect();
        assert_eq!(voices.len(), calls.min(3), "one line of each voice first: {made:?}");
    }

    #[rstest]
    #[case::first_line(false)]
    #[case::long_run(true)]
    fn a_write_error_stops_the_run(dir: TempDir, #[case] voice_in_cache: bool) {
        let list: Vec<Job> = (0..8).map(|n| job(&n.to_string(), &format!("t{n}"))).collect();
        if voice_in_cache {
            touch(&dir.path().join("k0.mp3"), b"a"); // no first line alone: the voice has a file
        }
        fs::create_dir_all(dir.path().join("k1.tmp")).unwrap(); // not even root can write this file
        fs::create_dir_all(dir.path().join("k0.tmp")).unwrap();
        let tts = FakeTts::default();
        let err = run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(1)).unwrap_err().to_string();
        assert!(err.contains("cannot write it to the cache"), "{err}");
        assert!(err.contains(".tmp"), "{err}");
        if !voice_in_cache {
            assert_eq!(tts.calls.lock().unwrap().len(), 1, "no other lines after the first line");
        }
    }

    #[rstest]
    fn the_same_error_gives_one_warning(dir: TempDir) {
        let jobs = jobs(&[job("0", "t0"), job("1", "fail 1"), job("2", "fail 2"), job("3", "fail 3")]);
        let (failed, logs) =
            crate::util::capture_logs(|| run_jobs(&jobs, &cfg(), dir.path(), &FakeTts::default(), &one()).unwrap().0);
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
        let base = out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m");
        assert!(base.join("1.mp3").is_file() && base.join("2.mp3").is_file());
        let mut escape = job("3", "c");
        escape.path = vec!["..".into(), "..".into(), "..".into(), "x".into()];
        touch(&cache.join("k3.mp3"), b"c");
        let (counts, _) = crate::util::capture_logs(|| apply(&jobs(&[a, escape]), &cache, &out, &manifest).unwrap());
        assert_eq!(counts, (1, 2));
        assert!(!base.join("2.mp3").exists() && !base.join("4.mp3").exists() && !dir.path().join("x.mp3").exists());
        assert_eq!(apply(&jobs(&[]), &cache, &out, &manifest).unwrap(), (0, 1));
        assert!(!out.join("Mod.esp.voices").exists());
    }

    #[rstest]
    #[case::plugin("Bloodmoon.esm", true)]
    #[case::parent("..", false)]
    #[case::here(".", false)]
    #[case::empty("", false)]
    #[case::slash("a/b.esp", false)]
    #[case::backslash("a\\b.esp", false)]
    fn a_source_is_one_plain_name(dir: TempDir, #[case] source: &str, #[case] placed: bool) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        let mut one = job("1", "a");
        one.source = source.into();
        touch(&cache.join("k1.mp3"), b"a");
        let (counts, _) = crate::util::capture_logs(|| apply(&jobs(&[one]), &cache, &out, &manifest).unwrap());
        assert_eq!(counts, (usize::from(placed), 0));
        let files = crate::util::walk_files(dir.path());
        assert_eq!(files.iter().filter(|f| f.ends_with("1.mp3")).count(), usize::from(placed), "{files:?}");
    }

    /// Up to mwpipe 1.11, the directory of a source had the name of the plugin. The manifest stays the same.
    #[rstest]
    fn copy_again_copies_only_the_given_keys(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("m.json"));
        touch(&cache.join("k1.mp3"), b"new");
        touch(&cache.join("k2.mp3"), b"new");
        let base = out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m");
        touch(&base.join("1.mp3"), b"old");
        touch(&base.join("2.mp3"), b"old");
        let entries = r#"{"Mod.esp/Sound/Vo/AIV/nord/m/1.mp3": "k1", "Mod.esp/Sound/Vo/AIV/nord/m/2.mp3": "k2",
            "Mod.esp/Sound/Vo/AIV/nord/m/3.mp3": "k1", "../../x.mp3": "k1"}"#;
        touch(&manifest, entries.as_bytes());
        let keys = HashSet::from(["k1".to_string()]);
        assert_eq!(copy_again(&cache, &out, &manifest, &keys).unwrap(), 1);
        assert_eq!(fs::read(base.join("1.mp3")).unwrap(), b"new");
        assert_eq!(fs::read(base.join("2.mp3")).unwrap(), b"old");
        assert!(!base.join("3.mp3").exists() && !dir.path().join("x.mp3").exists());
    }

    #[rstest]
    fn apply_renames_the_old_directories_of_the_sources(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&out.join("Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"), b"a");
        touch(&manifest, br#"{"Mod.esp/Sound/Vo/AIV/nord/m/1.mp3": "k1"}"#);
        assert!(output_dirs(&out).is_empty());
        assert_eq!(apply(&jobs(&[job("1", "a")]), &cache, &out, &manifest).unwrap(), (1, 0));
        assert!(!out.join("Mod.esp").exists());
        assert_eq!(output_dirs(&out), [out.join("Mod.esp.voices")]);
        let saved: BTreeMap<String, String> = load_json_or_default(&manifest).unwrap();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"]);
    }

    /// Up to mwpipe 1.8, the files were below `<root>/Sound/Vo/AIV`, and the manifest had no source.
    #[rstest]
    fn apply_moves_the_files_of_the_old_layout(dir: TempDir) {
        let (cache, out, manifest) = (dir.path().join("cache"), dir.path().join("out"), dir.path().join("voices.json"));
        touch(&cache.join("k1.mp3"), b"a");
        touch(&out.join("Sound/Vo/AIV/nord/m/1.mp3"), b"a");
        touch(&manifest, br#"{"nord/m/1.mp3": "k1"}"#);
        assert_eq!(output_dirs(&out), std::slice::from_ref(&out));
        assert_eq!(apply(&jobs(&[job("1", "a")]), &cache, &out, &manifest).unwrap(), (1, 1));
        assert!(!out.join("Sound").exists() && out.join("Mod.esp.voices/Sound/Vo/AIV/nord/m/1.mp3").is_file());
        assert_eq!(output_dirs(&out), [out.join("Mod.esp.voices")]);
        let saved: BTreeMap<String, String> = load_json_or_default(&manifest).unwrap();
        assert_eq!(saved.keys().collect::<Vec<_>>(), ["Mod.esp/Sound/Vo/AIV/nord/m/1.mp3"]);
    }

    #[rstest]
    #[case::all(0, &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"])]
    #[case::spread(4, &["0", "1", "4", "7"])]
    #[case::one(1, &["0"])]
    fn a_limit_takes_texts_from_all_parts(dir: TempDir, #[case] limit: usize, #[case] expected: &[&str]) {
        let list: Vec<Job> = (0..10).map(|i| job(&i.to_string(), &format!("text {i}"))).collect();
        let jobs = jobs(&list);
        let mut cfg = cfg();
        cfg.lines.limit = limit;
        let selection = select(&jobs, &cfg, dir.path());
        // one voice: the first text is the probe, the others are each n-th text of the rest
        let ids: Vec<&str> = selection.jobs().map(|j| j.path[2].as_str()).collect();
        assert_eq!(ids, expected);
    }

    #[rstest]
    fn a_run_measures_the_rate(dir: TempDir) {
        let list: Vec<Job> = (0..=MIN_SAMPLES).map(|i| job(&i.to_string(), &"x".repeat(i + 1))).collect();
        let (result, _) =
            crate::util::capture_logs(|| run_jobs(&jobs(&list), &cfg(), dir.path(), &FakeTts::default(), &one()));
        let rate = result.unwrap().1.unwrap();
        // the first text is not measured: the server can load the model then
        assert_eq!(
            (rate.texts, rate.model.as_str(), rate.servers.as_slice()),
            (MIN_SAMPLES, "m", &["tts".to_string()][..])
        );
        assert!(rate.seconds_per_text >= 0.0 && rate.seconds_per_character >= 0.0);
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

    /// The answer of the server: WAV, or MP3 (`TONE`, 22050 Hz). Both become an MP3 file with a peak of −1 dBFS.
    #[rstest]
    #[case::wav(wav_answer(), 24_000)]
    #[case::mp3(crate::voices::audio::tests::TONE.to_vec(), 22_050)]
    fn the_answer_becomes_one_mp3_file(#[case] answer: Vec<u8>, #[case] rate: u32) {
        let mp3 = http_tts(Some((200, &answer)), None).speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap();
        assert!((0.85..0.95).contains(&peak(&mp3)), "{}", peak(&mp3));
        assert_eq!(audio::decode_mp3(&mp3).unwrap().rate, rate);
    }

    #[rstest]
    #[case::text(&b"{\"error\": 1}"[..])]
    #[case::damaged_wav(&b"RIFF....WAVEfmt "[..])]
    fn an_answer_that_is_not_audio_is_an_error(#[case] answer: &[u8]) {
        let result = http_tts(Some((200, answer)), None).speak(&cfg().tts, &first(), &Speaker::named("v"), "t");
        assert!(result.is_err());
    }

    #[test]
    fn a_text_answer_names_the_formats() {
        let err =
            http_tts(Some((200, b"{}")), None).speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap_err();
        assert!(err.to_string().contains("did not send WAV or MP3"), "{err}");
    }

    #[test]
    fn a_server_that_rejects_wav_gets_mp3_requests() {
        let http = FakeHttp::new(Some((200, crate::voices::audio::tests::TONE.to_vec())));
        http.script.lock().unwrap().push_back(Some((400, b"unsupported response_format: wav".to_vec())));
        let tts = fake_tts(http, Keys::new());
        let (_, logs) = crate::util::capture_logs(|| {
            for _ in 0..2 {
                tts.speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap();
            }
        });
        assert_eq!(formats(&tts), ["wav", "mp3", "mp3"]);
        let notes: Vec<_> = logs.iter().filter(|(_, line)| line.contains("does not send WAV")).collect();
        assert_eq!(notes.len(), 1, "{logs:?}");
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
