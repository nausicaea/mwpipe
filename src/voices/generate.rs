//! Generation: the texts that a run makes, and the workers that ask the TTS servers for them.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use indexmap::IndexMap;

use crate::bail;
use crate::util::{Context, Result, write_atomic};

use super::Dir;
use super::cache::{Job, cached, pending};
use super::cloning::Speaker;
use super::config::{Server, VOICE_REF, VoiceConfig};
use super::estimate::{Rate, Sample};
use super::target::Target;
use super::tts::Tts;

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

/// The queue of `speak_all`, which all workers share.
struct Queue<'a> {
    state: Mutex<QueueState<'a>>,
    changed: Condvar,
}

struct QueueState<'a> {
    /// The jobs that no worker took.
    waiting: VecDeque<&'a Job>,
    /// The number of workers that make jobs now.
    active: usize,
    /// True if the run stopped: the workers get no more jobs.
    stopped: bool,
}

impl<'a> Queue<'a> {
    fn new(jobs: &[&'a Job]) -> Self {
        let state = QueueState { waiting: jobs.iter().copied().collect(), active: 0, stopped: false };
        Queue { state: Mutex::new(state), changed: Condvar::new() }
    }

    /// The next jobs, at most `most`. Wait while the queue is empty and other workers make jobs: a job can come back.
    /// Empty when no jobs are left.
    fn take(&self, most: usize) -> Vec<&'a Job> {
        let Ok(mut state) = self.state.lock() else { return Vec::new() };
        loop {
            if state.stopped {
                return Vec::new();
            }
            let count = most.min(state.waiting.len());
            if count > 0 {
                state.active += 1;
                return state.waiting.drain(..count).collect();
            }
            if state.active == 0 {
                return Vec::new();
            }
            match self.changed.wait(state) {
                Ok(changed) => state = changed,
                Err(_) => return Vec::new(),
            }
        }
    }

    /// A worker stopped with the jobs of `take`: `back` puts jobs into the queue again.
    fn finish(&self, back: Vec<&'a Job>) {
        if let Ok(mut state) = self.state.lock() {
            state.active -= 1;
            state.waiting.extend(back);
        }
        self.changed.notify_all();
    }

    /// Give no more jobs to the workers.
    fn stop(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.stopped = true;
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
    let queue = Queue::new(jobs);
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
        for Answer { job, audio, time } in answers {
            done += 1;
            match audio.map(|audio| write_atomic(&cached(cache, job), &audio)) {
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
    let left = queue.state.into_inner().map(|state| state.waiting).unwrap_or_default();
    failed.extend(left.into_iter().map(|job| (job, NO_SERVER.to_string())));
    Ok(Spoken { failed, samples })
}

/// The result of `speak_all`.
struct Spoken<'a> {
    /// The jobs that failed, with the error text.
    failed: Vec<(&'a Job, String)>,
    /// The time of each text that the service made.
    samples: Vec<Sample>,
}

/// The answer of a worker.
struct Answer<'a> {
    job: &'a Job,
    audio: Result<Vec<u8>>,
    /// The time of the request.
    time: Duration,
}

/// A worker makes no more batches after this number of batches that failed one after the other.
const FAILED_BATCHES: usize = 2;

/// One worker of `speak_all`: make the jobs of the queue on one server, in batches of `batch` lines. If a batch fails,
/// make its lines one at a time: one bad line does not stop the others, and the error names the line.
fn work<'a>(queue: &Queue<'a>, sender: &mpsc::Sender<Answer<'a>>, cfg: &VoiceConfig, tts: &dyn Tts, backend: &Backend) {
    let server = &backend.server;
    let mut failed_batches = 0;
    loop {
        let jobs = queue.take(if failed_batches < FAILED_BATCHES { server.batch } else { 1 });
        if jobs.is_empty() {
            return;
        }
        if jobs.len() > 1 {
            match speak_batch(&jobs, cfg, tts, backend) {
                Some(Ok(answers)) => {
                    failed_batches = 0;
                    let sent = answers.into_iter().all(|answer| sender.send(answer).is_ok());
                    queue.finish(Vec::new());
                    if !sent {
                        return;
                    }
                    continue;
                }
                Some(Err(err)) => {
                    failed_batches += 1;
                    let next = if failed_batches < FAILED_BATCHES { "" } else { ", and all lines after them" };
                    log::warn!(
                        "voices: a batch of {} lines failed on the TTS server {}: {err}. mwpipe makes these lines one \
                         at a time{next}.",
                        jobs.len(),
                        server.name
                    );
                }
                None => {}
            }
        }
        for (n, job) in jobs.iter().enumerate() {
            let start = Instant::now();
            let audio = tts.speak(&cfg.tts, server, &speaker(backend, job), &job.text);
            let time = start.elapsed();
            if audio.is_err()
                && let Err(down) = tts.check(server)
            {
                // the server failed, not the line: another server makes it
                log::warn!("voices: mwpipe stops using the TTS server {}: {down}", server.name);
                queue.finish(jobs[n..].to_vec());
                return;
            }
            if sender.send(Answer { job, audio, time }).is_err() {
                queue.finish(Vec::new());
                return;
            }
        }
        queue.finish(Vec::new());
    }
}

/// The speaker of a job on a server.
fn speaker<'a>(backend: &'a Backend, job: &Job) -> Cow<'a, Speaker> {
    match backend.speakers.get(&job.voice) {
        Some(speaker) => Cow::Borrowed(speaker),
        None => Cow::Owned(Speaker::named(&job.voice)),
    }
}

/// The answers for jobs in one request. `None` if a job has no reference clip: a batch cannot contain a voice name of
/// the server.
fn speak_batch<'a>(
    jobs: &[&'a Job],
    cfg: &VoiceConfig,
    tts: &dyn Tts,
    backend: &Backend,
) -> Option<Result<Vec<Answer<'a>>>> {
    let speakers: Vec<_> = jobs.iter().map(|job| speaker(backend, job)).collect();
    if !speakers.iter().all(|speaker| speaker.fields.contains_key(VOICE_REF)) {
        return None;
    }
    let lines: Vec<(&Speaker, &str)> = speakers.iter().map(AsRef::as_ref).zip(jobs.iter().map(|j| &*j.text)).collect();
    let start = Instant::now();
    let audio = match tts.speak_batch(&cfg.tts, &backend.server, &lines) {
        Ok(audio) => audio,
        Err(err) => return Some(Err(err)),
    };
    // a batch does not give the time of one line: divide the time by the characters
    let time = start.elapsed();
    let chars = |job: &Job| job.text.chars().count().max(1) as f64;
    let total: f64 = jobs.iter().map(|job| chars(job)).sum();
    let answers = jobs.iter().zip(audio);
    Some(Ok(answers.map(|(job, a)| Answer { job, audio: Ok(a), time: time.mul_f64(chars(job) / total) }).collect()))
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
    /// or "5 of 12 texts (6 files, --limit or limit in [lines])".
    pub fn describe(&self, jobs: &IndexMap<Dir, Job>) -> String {
        let chosen: HashSet<&str> = self.jobs().map(|j| j.key.as_str()).collect();
        let files = jobs.values().filter(|job| chosen.contains(job.key.as_str())).count();
        match chosen.len() {
            n if n < self.texts => format!("{n} of {} texts ({files} files, --limit or limit in [lines])", self.texts),
            n => format!("{n} texts ({files} files)"),
        }
    }
}

/// Select the texts that a run makes: the texts that are not in the cache, at most `limit` of `[lines]` (or `--limit`). The
/// probes come first, thus a short test run has as many voices as possible. With a limit, the other texts are
/// a sample from all parts of the load order (each n-th text), thus the run measures a typical rate.
pub fn select<'a>(jobs: &'a IndexMap<Dir, Job>, cfg: &VoiceConfig, cache: &Path) -> Selection<'a> {
    let todo = pending(jobs, cache);
    // a voice with a file in the cache works: check only the other voices
    let known: HashSet<&str> =
        jobs.values().filter(|job| !todo.contains_key(job.key.as_str())).map(|job| job.voice.as_str()).collect();
    let mut first: IndexMap<&str, &Job> = IndexMap::new();
    for job in todo.values().filter(|job| !known.contains(job.voice.as_str())) {
        first.entry(job.voice.as_str()).or_insert(job);
    }
    let mut probes: Vec<&Job> = first.values().copied().collect();
    let probed: HashSet<&str> = probes.iter().map(|p| p.key.as_str()).collect();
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
    let target = path.split_last().and_then(|(_, dir)| Target::of(dir));
    match target.map(|target| (target, target.group(), target.actor())) {
        Some((Target::Creature(_), group, Some(actor))) => format!("{group} or {actor}"),
        Some((Target::Npc { .. }, group, Some(actor))) => format!("{actor} ({group})"),
        Some((_, group, None)) => group,
        None => path.join("/"),
    }
}

/// The servers for the log: "name (endpoint)", joined.
fn names(backends: &[Backend]) -> String {
    backends.iter().map(|b| format!("{} ({})", b.server.name, b.server.endpoint)).collect::<Vec<_>>().join(", ")
}

/// The result of `run_jobs`.
#[derive(Debug, Default)]
pub struct RunResult {
    /// The targets that failed.
    pub failed: Vec<String>,
    /// The rate of the run, without the first line: the server can load the model then.
    pub rate: Option<Rate>,
}

/// Make the files that are not in the cache. A failed line does not stop the others.
///
/// First, make one file for each voice that has no file in the cache. If the service rejects such a voice, stop
/// before the long run: all lines with that voice would fail. The files that the service made stay in the cache.
pub fn run_jobs(
    jobs: &IndexMap<Dir, Job>,
    cfg: &VoiceConfig,
    cache: &Path,
    tts: &dyn Tts,
    backends: &[Backend],
) -> Result<RunResult> {
    fs::create_dir_all(cache).ctx(cache)?;
    let selection = select(jobs, cfg, cache);
    if selection.jobs().next().is_none() {
        return Ok(RunResult::default());
    }
    log::info!("voices: making {} with {}", selection.describe(jobs), names(backends));
    let Selection { probes, rest, .. } = selection;
    if let Some(job) = probes.first() {
        // one line alone first: an error of the service (not of a voice) then stops the step at once
        log::info!("voices: trying one line for each of {} voices that have no file in the cache", probes.len());
        if let Some((_, err)) = speak_all(&[job], cfg, cache, tts, backends)?.failed.pop() {
            bail!(
                "The TTS service did not make the first line ({}, voice {:?}): {err}\nLook at the log of the TTS \
                 service, then run the step again.",
                job.path.join("/"),
                job.voice
            );
        }
    }
    let start = Instant::now();
    let Spoken { failed: rejected, mut samples } =
        speak_all(probes.get(1..).unwrap_or_default(), cfg, cache, tts, backends)?;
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
    let Spoken { failed, samples: more } = speak_all(&rest, cfg, cache, tts, backends)?;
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
    Ok(RunResult { failed: failed.iter().map(|(job, _)| job.path.join("/")).collect(), rate })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{dir, touch};
    use crate::util::sorted_dir;
    use crate::voices::cache::needs_generation;
    use crate::voices::cache::tests::{job, jobs};
    use crate::voices::estimate::MIN_SAMPLES;
    use crate::voices::tts::tests::{FakeTts, cfg, first, with_clip};
    use rstest::rstest;
    use tempfile::TempDir;

    /// The first server of `cfg`, with no speakers.
    fn one() -> Vec<Backend> {
        vec![Backend { server: first(), speakers: Speakers::new() }]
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
                server: Server { name: name.to_string(), endpoint: format!("http://{name}/v1"), concurrency, batch: 1 },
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
        let failed = run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(concurrency)).unwrap().failed;
        assert!(failed.is_empty());
        assert_eq!(sorted_dir(dir.path()).len(), 20);
        let servers = tts.servers.lock().unwrap().clone();
        let calls = tts.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 20);
        for (server, (voice, _)) in servers.iter().zip(&calls) {
            assert_eq!(voice, &format!("{server}-profile"));
        }
    }

    /// One server with batches of 4 lines. The voice "v" has a clip.
    fn batches() -> Vec<Backend> {
        let speakers = Speakers::from([("v".to_string(), with_clip("A"))]);
        vec![Backend { server: Server { batch: 4, ..first() }, speakers }]
    }

    #[rstest]
    #[case::all_good(&[], "v", &[4, 4, 2], &[])]
    #[case::one_bad_line(&[3], "v", &[4, 4, 2], &["nord/m/3"])]
    #[case::no_batches_after_two_failures(&[1, 6], "v", &[4, 4], &["nord/m/1", "nord/m/6"])]
    #[case::voice_without_a_clip(&[], "w", &[], &[])]
    fn a_server_makes_batches(
        dir: TempDir,
        #[case] bad: &[usize],
        #[case] voice: &str,
        #[case] sizes: &[usize],
        #[case] failed: &[&str],
    ) {
        touch(&dir.path().join("old.mp3"), b"a");
        let text = |i| if bad.contains(&i) { format!("fail {i}") } else { format!("t{i}") };
        let mut list: Vec<Job> = (0..10).map(|i| job(&i.to_string(), &text(i))).collect();
        list.push(Job { key: "old".into(), ..job("old", "old") }); // the voice works: no first line alone
        list.iter_mut().for_each(|job| job.voice = voice.into());
        let tts = FakeTts::default();
        let (result, _) =
            crate::util::capture_logs(|| run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &batches()).unwrap());
        assert_eq!(*tts.batches.lock().unwrap(), sizes);
        assert_eq!(result.failed, failed);
        assert_eq!(sorted_dir(dir.path()).len(), 11 - bad.len());
    }

    #[rstest]
    #[case::first_down(&["tts"], "b")]
    #[case::second_down(&["b"], "tts")]
    fn a_server_that_stops_gives_its_jobs_to_the_others(dir: TempDir, #[case] down: &[&str], #[case] working: &str) {
        let list: Vec<Job> = (0..6).map(|i| job(&i.to_string(), &format!("t{i}"))).collect();
        let tts = FakeTts { down: down.iter().map(ToString::to_string).collect(), ..FakeTts::default() };
        let (failed, _) =
            crate::util::capture_logs(|| run_jobs(&jobs(&list), &cfg(), dir.path(), &tts, &two(1)).unwrap().failed);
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

    #[rstest]
    fn failures_are_reported_and_the_others_continue(dir: TempDir) {
        let jobs = jobs(&[job("0", "t0"), job("1", "fail"), job("2", "t2")]);
        let tts = FakeTts::default();
        let (failed, _) =
            crate::util::capture_logs(|| run_jobs(&jobs, &cfg(), dir.path(), &tts, &one()).unwrap().failed);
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
        fs::create_dir_all(dir.path().join("k1.mp3.tmp")).unwrap(); // not even root can write this file
        fs::create_dir_all(dir.path().join("k0.mp3.tmp")).unwrap();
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
        let (failed, logs) = crate::util::capture_logs(|| {
            run_jobs(&jobs, &cfg(), dir.path(), &FakeTts::default(), &one()).unwrap().failed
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
    #[case::rank(&["nord", "m", "hlaalu", "2", "1"], "hlaalu (nord/m)")]
    fn config_entry_names_the_setting(#[case] path: &[&str], #[case] expected: &str) {
        let path: Vec<String> = path.iter().map(|p| p.to_string()).collect();
        assert_eq!(config_entry(&path), expected);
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
        let rate = result.unwrap().rate.unwrap();
        // the first text is not measured: the server can load the model then
        assert_eq!(
            (rate.texts, rate.model.as_str(), rate.servers.as_slice()),
            (MIN_SAMPLES, "m", &["tts".to_string()][..])
        );
        assert!(rate.seconds_per_text >= 0.0 && rate.seconds_per_character >= 0.0);
    }
}
