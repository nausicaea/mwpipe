//! The client for the TTS servers: servers with the OpenAI-compatible endpoint `POST /v1/audio/speech`.

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde_json::{Map, Value};

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Error, Result, map_texts};

use super::audio;
use super::cloning::Speaker;
use super::config::{RANDOM_SEED, Server, TtsConfig, VOICE_REF};
use super::speed;

/// The largest audio answer for one line.
pub const MAX_AUDIO: u64 = 64 << 20;
/// The largest answer for a batch of lines.
const MAX_BATCH_ANSWER: u64 = 256 << 20;
/// The fields of a line in a batch that audio.cpp reads directly. The other fields go into `options`.
pub const LINE_FIELDS: [&str; 2] = [VOICE_REF, "reference_text"];

/// The number of requests for one line when the connection fails or a proxy answers with a temporary error.
const ATTEMPTS: u32 = 3;

/// The TTS servers. Workers call it from more than one thread. Tests replace it.
pub trait Tts: Sync {
    /// The audio of one line from one server, as MP3 (the file of the cache).
    fn speak(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str) -> Result<Vec<u8>>;
    /// The same for more lines in one request, in the order of `lines`. If one line fails, the full batch fails.
    fn speak_batch(&self, cfg: &TtsConfig, server: &Server, lines: &[(&Speaker, &str)]) -> Result<Vec<Vec<u8>>>;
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

/// A random number for `RANDOM_SEED`. It is less than 2^31, because some servers read a signed number of 32 bits.
fn random_seed() -> u64 {
    // the standard library gives each `RandomState` different keys
    RandomState::new().hash_one(0) >> 33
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
    /// One request. The result is the body of the answer, with at most `max` bytes.
    fn attempt(&self, request: Request, max: u64) -> Attempt {
        let response = match self.http.send(request) {
            Ok(response) => response,
            Err(err) => return Attempt::Retry(err),
        };
        let status = response.status;
        let mut audio = Vec::new();
        if let Err(err) = response.body.take(max + 1).read_to_end(&mut audio) {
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
        if audio.len() as u64 > max {
            return Attempt::Done(Err(Error::new(format!(
                "the audio of one request is larger than {} MiB",
                max >> 20
            ))));
        }
        Attempt::Done(Ok(audio))
    }

    /// The requests for a line in the format `format` ("wav" or "mp3"). The result is `Done` or `Rejected`.
    fn post(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str, format: &str) -> Attempt {
        let mut body = more_fields(cfg, speaker);
        correct_speed(&mut body, speaker, text);
        for (field, value) in [("model", cfg.model.as_str()), ("voice", &speaker.voice), ("input", text)] {
            body.insert(field.into(), value.into());
        }
        body.insert("response_format".into(), format.into());
        if let Some(language) = &cfg.language {
            body.insert("language".into(), language.as_str().into());
        }
        match self.send(server, "audio/speech", body, Duration::from_secs(cfg.timeout), MAX_AUDIO) {
            Attempt::Done(Ok(audio)) if !audio::is_wav(&audio) && !is_mp3(&audio) => Attempt::Done(Err(Error::new(
                "the TTS service did not send WAV or MP3. Use a server that supports response_format \"wav\" or \"mp3\".",
            ))),
            other => other,
        }
    }

    /// Send a JSON body to `<endpoint>/<path>`, and send it again after a temporary error. The result is `Done` or
    /// `Rejected`.
    fn send(&self, server: &Server, path: &str, body: Map<String, Value>, timeout: Duration, max: u64) -> Attempt {
        let body = Value::Object(body).to_string().into_bytes();
        let mut headers = auth_headers(&self.keys, server);
        headers.push(("content-type".into(), "application/json".into()));
        let mut attempt = 1;
        loop {
            let request = Request {
                method: "POST".into(),
                url: format!("{}/{path}", server.endpoint),
                headers: headers.clone(),
                body: Body::Bytes(body.clone()),
                timeout,
            };
            let err = match self.attempt(request, max) {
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

/// The JSON fields of `[tts.fields]` and the speaker, for one line.
fn more_fields(cfg: &TtsConfig, speaker: &Speaker) -> Map<String, Value> {
    // these fields come first in a request: they cannot replace the fields that mwpipe sets
    let seed = random_seed().to_string();
    let fill = |value| map_texts(value, &|text| text.replace(RANDOM_SEED, &seed));
    let mut fields: Map<_, _> = cfg.fields.iter().map(|(k, v)| (k.clone(), fill(v))).collect();
    fields.extend(speaker.fields.clone());
    fields
}

/// Correct the speed of a line with CMU symbols: multiply `speed` in the options of the request (default 1).
fn correct_speed(options: &mut Map<String, Value>, speaker: &Speaker, text: &str) {
    let Some(correction) = speaker.frames_per_letter.and_then(|frames| speed::correction(text, frames)) else { return };
    let set = options.get("speed").or_else(|| options.get("options")?.get("speed")).and_then(Value::as_f64);
    options.insert("speed".into(), (set.unwrap_or(1.0) * correction).into());
}

/// One line of a batch. audio.cpp ignores a field that it does not know, but it reads all `options`.
fn batch_line(cfg: &TtsConfig, speaker: &Speaker, text: &str) -> Value {
    let (mut line, mut options): (Map<_, _>, Map<_, _>) =
        more_fields(cfg, speaker).into_iter().partition(|(name, _)| LINE_FIELDS.contains(&name.as_str()));
    if let Some(Value::Object(more)) = options.remove("options") {
        options.extend(more);
    }
    correct_speed(&mut options, speaker, text);
    line.insert("text".into(), text.into());
    line.insert("options".into(), options.into());
    if let Some(language) = &cfg.language {
        line.insert("language".into(), language.as_str().into());
    }
    line.into()
}

/// The WAV files of a batch: audio.cpp sends server-sent events, one for each line, or an error.
fn batch_audio(answer: &[u8], count: usize) -> Result<Vec<Vec<u8>>> {
    let mut lines: Vec<Option<Vec<u8>>> = vec![None; count];
    for event in String::from_utf8_lossy(answer).lines().filter_map(|line| line.strip_prefix("data: ")) {
        if event == "[DONE]" {
            break;
        }
        let event: Value = serde_json::from_str(event)
            .map_err(|err| Error::new(format!("the TTS service sent a batch that mwpipe cannot read: {err}")))?;
        match event["type"].as_str() {
            Some("error") => bail!("the TTS service did not make a batch: {}", event["error"]["message"]),
            Some("task.batch.result") => {
                let place = event["index"].as_u64().and_then(|index| lines.get_mut(usize::try_from(index).ok()?));
                let audio = event["result"]["audio"].as_str().and_then(|text| {
                    base64::engine::general_purpose::STANDARD.decode(text).ok().filter(|audio| audio::is_wav(audio))
                });
                match (place, audio) {
                    (Some(place), Some(audio)) => *place = Some(audio),
                    _ => bail!("the TTS service sent a batch result without a line or without WAV audio"),
                }
            }
            _ => {}
        }
    }
    match lines.into_iter().collect() {
        Some(lines) => Ok(lines),
        None => bail!("the TTS service did not send all lines of a batch of {count}"),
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

    fn speak_batch(&self, cfg: &TtsConfig, server: &Server, lines: &[(&Speaker, &str)]) -> Result<Vec<Vec<u8>>> {
        let requests: Vec<Value> = lines.iter().map(|(speaker, text)| batch_line(cfg, speaker, text)).collect();
        let body = Map::from_iter([("model".into(), cfg.model.as_str().into()), ("requests".into(), requests.into())]);
        let timeout = Duration::from_secs(cfg.timeout.saturating_mul(lines.len() as u64));
        let answer = match self.send(server, "tasks/batch", body, timeout, MAX_BATCH_ANSWER) {
            Attempt::Done(result) => result?,
            Attempt::Rejected(err) | Attempt::Retry(err) => return Err(err),
        };
        batch_audio(&answer, lines.len())?.iter().map(|wav| audio::encode_line(wav)).collect()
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::nexus::Response;
    use crate::voices::config::VoiceConfig;
    use rstest::rstest;
    use serde_json::Value;
    use std::collections::VecDeque;

    /// A TTS service that gives the text as audio and records the calls. "fail" in a text gives an error.
    #[derive(Default)]
    pub struct FakeTts {
        pub calls: Mutex<Vec<(String, String)>>,
        /// The server of each call.
        pub servers: Mutex<Vec<String>>,
        /// The number of lines of each batch.
        pub batches: Mutex<Vec<usize>>,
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

        fn speak_batch(&self, cfg: &TtsConfig, server: &Server, lines: &[(&Speaker, &str)]) -> Result<Vec<Vec<u8>>> {
            self.batches.lock().unwrap().push(lines.len());
            if lines.iter().any(|(_, text)| text.contains("fail")) {
                bail!("boom");
            }
            lines.iter().map(|(speaker, text)| self.speak(cfg, server, speaker, text)).collect()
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
            let body = crate::testutil::json_body(&request.body);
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
        audio::wav(&crate::testutil::tone(24_000, 0.2, 0.1))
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

    pub fn cfg() -> VoiceConfig {
        VoiceConfig::parse("[tts]\nendpoint = \"http://tts/v1\"\nmodel = \"m\"\n").unwrap()
    }

    /// The first server of `cfg`.
    pub fn first() -> Server {
        cfg().tts.servers[0].clone()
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

    /// The answer of audio.cpp to a batch: one event for each of `indexes`, and then `last`.
    fn batch_answer(indexes: &[usize], last: &str) -> Vec<u8> {
        let audio = base64::engine::general_purpose::STANDARD.encode(wav_answer());
        let event =
            |index| serde_json::json!({"type": "task.batch.result", "index": index, "result": {"audio": audio}});
        let events: String = indexes.iter().map(|&index| format!("data: {}\n\n", event(index))).collect();
        format!("{events}data: {last}\n\ndata: [DONE]\n\n").into_bytes()
    }

    const DONE: &str = r#"{"type":"task.batch.done","result_count":2}"#;

    /// A speaker with a clip, as `method = "inline"` for audio.cpp makes it.
    pub fn with_clip(clip: &str) -> Speaker {
        let mut speaker = Speaker::named("nord-m");
        speaker.fields.insert(VOICE_REF.into(), clip.into());
        speaker.fields.insert("reference_text".into(), "Words.".into());
        speaker
    }

    #[test]
    fn speak_batch_sends_all_lines_in_one_request() {
        let tts = http_tts(Some((200, &batch_answer(&[1, 0], DONE))), Some("secret"));
        let mut cfg = cfg().tts;
        cfg.language = Some("en".into());
        cfg.fields.insert("num_inference_steps".into(), 16.into());
        cfg.fields.insert("options".into(), serde_json::json!({"shift": 0.2}));
        let (a, b) = (with_clip("A"), with_clip("B"));
        let audio = tts.speak_batch(&cfg, &first(), &[(&a, "One."), (&b, "Two.")]).unwrap();
        assert!(audio.len() == 2 && audio.iter().all(|mp3| is_mp3(mp3)));
        let sent = tts.http.sent.lock().unwrap();
        let (method, url, headers, body) = &sent[0];
        assert_eq!((method.as_str(), url.as_str()), ("POST", "http://tts/v1/tasks/batch"));
        assert!(headers.contains(&("authorization".to_string(), "Bearer secret".to_string())));
        let line = |clip: &str, text: &str| {
            serde_json::json!({"text": text, "language": "en", "voice_ref": clip, "reference_text": "Words.",
                               "options": {"num_inference_steps": 16, "shift": 0.2}})
        };
        let expected = serde_json::json!({"model": "m", "requests": [line("A", "One."), line("B", "Two.")]});
        assert_eq!(body.as_ref(), Some(&expected));
    }

    #[rstest]
    #[case::symbols("Go to the [T EY1 B AH0 L].", "{}", Some(100.0), Some(1.824))] // 23.9 / 13.1 letters
    #[case::speed_of_the_settings("Go to the [T EY1 B AH0 L].", r#"{"speed": 0.5}"#, Some(100.0), Some(0.912))]
    #[case::speed_in_options("Go to the [T EY1 B AH0 L].", r#"{"options": {"speed": 0.5}}"#, Some(100.0), Some(0.912))]
    #[case::plain_text("Go to the table.", "{}", Some(100.0), None)]
    #[case::other_server("Go to the [T EY1 B AH0 L].", "{}", None, None)]
    fn cmu_symbols_change_the_speed(
        #[case] text: &str,
        #[case] fields: &str,
        #[case] frames_per_letter: Option<f64>,
        #[case] expected: Option<f64>,
    ) {
        let mut cfg = cfg().tts;
        cfg.fields = serde_json::from_str(fields).unwrap();
        let speaker = Speaker { frames_per_letter, ..with_clip("A") };
        let tts = http_tts(Some((200, &wav_answer())), None);
        tts.speak(&cfg, &first(), &speaker, text).unwrap();
        let single = tts.http.sent.lock().unwrap()[0].3.clone().unwrap();
        for options in [&single, &batch_line(&cfg, &speaker, text)["options"]] {
            let speed = options.get("speed").and_then(Value::as_f64);
            assert_eq!(speed.map(|s| (s * 1000.0).round() / 1000.0), expected, "{options}");
        }
    }

    #[rstest]
    #[case::error_event(200, batch_answer(&[0], r#"{"type":"error","error":{"message":"boom"}}"#), "boom")]
    #[case::line_missing(200, batch_answer(&[0], DONE), "did not send all lines of a batch of 2")]
    #[case::unknown_line(200, batch_answer(&[0, 2], DONE), "without a line or without WAV")]
    #[case::no_audio(200, br#"data: {"type":"task.batch.result","index":0,"result":{"audio":"AAAA"}}"#.to_vec(), "without WAV")]
    #[case::not_json(200, b"data: x".to_vec(), "cannot read")]
    #[case::other_server(404, b"not found".to_vec(), "HTTP 404")]
    fn a_bad_batch_is_an_error(#[case] status: u16, #[case] answer: Vec<u8>, #[case] message: &str) {
        let tts = http_tts(Some((status, &answer)), None);
        let speaker = with_clip("A");
        let err = tts.speak_batch(&cfg().tts, &first(), &[(&speaker, "One."), (&speaker, "Two.")]).unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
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

    #[test]
    fn each_request_has_the_fields_of_the_settings_with_a_new_seed() {
        let tts = http_tts(Some((200, &wav_answer())), None);
        let mut cfg = cfg().tts;
        cfg.fields.insert("params".into(), serde_json::json!({"seed": RANDOM_SEED, "steps": 32}));
        let mut speaker = Speaker::named("ref");
        speaker.fields.insert("ref_text".into(), "Say {random_seed}.".into());
        for _ in 0..3 {
            tts.speak(&cfg, &first(), &speaker, "Hi {random_seed}.").unwrap();
        }
        let sent = tts.http.sent.lock().unwrap();
        let seeds: HashSet<u32> = sent
            .iter()
            .map(|request| {
                let body = request.3.as_ref().unwrap();
                assert_eq!(body["params"]["steps"], 32);
                // only the fields of the settings have the placeholder
                assert_eq!(
                    (&body["ref_text"], &body["input"]),
                    (&"Say {random_seed}.".into(), &"Hi {random_seed}.".into())
                );
                body["params"]["seed"].as_str().unwrap().parse().unwrap()
            })
            .collect();
        assert!(seeds.len() == 3 && seeds.iter().all(|seed| *seed < 1 << 31), "{seeds:?}");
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

    #[test]
    fn each_server_gets_only_its_own_key() {
        let http = FakeHttp::new(Some((200, wav_answer())));
        let tts = fake_tts(http, Keys::from([("b".to_string(), "key-b".to_string())]));
        for name in ["tts", "b"] {
            let server = Server { name: name.into(), endpoint: format!("http://{name}/v1"), concurrency: 1, batch: 1 };
            tts.speak(&cfg().tts, &server, &Speaker::named("v"), "t").unwrap();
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
    #[case::text(&b"{\"error\": 1}"[..], "did not send WAV or MP3")]
    #[case::damaged_wav(&b"RIFF....WAVEfmt "[..], "cannot decode the WAV file")]
    fn an_answer_that_is_not_audio_is_an_error(#[case] answer: &[u8], #[case] message: &str) {
        let err =
            http_tts(Some((200, answer)), None).speak(&cfg().tts, &first(), &Speaker::named("v"), "t").unwrap_err();
        assert!(err.to_string().contains(message), "{err}");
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
}
