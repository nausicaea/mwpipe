//! The client for the TTS servers: servers with the OpenAI-compatible endpoint `POST /v1/audio/speech`.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Error, Result};

use super::audio;
use super::cloning::Speaker;
use super::config::{Server, TtsConfig};

/// The largest audio answer for one line.
pub const MAX_AUDIO: u64 = 64 << 20;

/// The number of requests for one line when the connection fails or a proxy answers with a temporary error.
const ATTEMPTS: u32 = 3;

/// The TTS servers. Workers call it from more than one thread. Tests replace it.
pub trait Tts: Sync {
    /// The audio of one line from one server, as MP3 (the file of the cache).
    fn speak(&self, cfg: &TtsConfig, server: &Server, speaker: &Speaker, text: &str) -> Result<Vec<u8>>;
    /// The number of lines where `speak` found breaths, since the last call. With `remove_breaths` in `[tts]`, `speak`
    /// removed them.
    fn take_with_breaths(&self) -> usize {
        0
    }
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
    /// The number of lines with breaths (`audio::remove_breaths`) since `take_with_breaths`.
    with_breaths: AtomicUsize,
}

impl HttpTts {
    /// `keys`: the optional API key of each server (`settings::read_tts_keys`).
    pub fn new(keys: Keys) -> Self {
        HttpTts {
            http: UreqHttp::new(),
            keys,
            sleep: std::thread::sleep,
            mp3_only: Mutex::default(),
            with_breaths: AtomicUsize::new(0),
        }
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
        let (mp3, breaths) = audio::encode_line(&answer, cfg.remove_breaths)?;
        if breaths > 0 {
            self.with_breaths.fetch_add(1, Ordering::Relaxed);
            let result = if cfg.remove_breaths { "removed" } else { "kept" };
            log::debug!("voices: {result} {breaths} breaths in the line of {}: {text:?}", server.name);
        }
        Ok(mp3)
    }

    fn take_with_breaths(&self) -> usize {
        self.with_breaths.swap(0, Ordering::Relaxed)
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
        /// The servers that do not answer.
        pub down: std::collections::HashSet<String>,
        /// The answer of `take_with_breaths`.
        pub with_breaths: usize,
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

        fn take_with_breaths(&self) -> usize {
            self.with_breaths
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
        HttpTts { http, keys, sleep: |_| {}, mp3_only: Mutex::default(), with_breaths: AtomicUsize::new(0) }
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

    /// `speak` counts the breaths, and removes them only with `remove_breaths`.
    #[rstest]
    #[case::removed(true, 1.0..1.3, "removed 1 breaths")]
    #[case::kept(false, 1.55..1.8, "kept 1 breaths")]
    fn speak_removes_the_breaths_on_request(
        #[case] remove_breaths: bool,
        #[case] length: std::ops::Range<f32>,
        #[case] message: &str,
    ) {
        let mut cfg = cfg();
        cfg.tts.remove_breaths = remove_breaths;
        let source = audio::tests::parts(24_000, &[(0.2, 0.02), (0.4, 0.0), (1.0, 0.4)]);
        let tts = http_tts(Some((200, &audio::wav(&source))), None);
        let (mp3, logs) = crate::util::capture_logs(|| tts.speak(&cfg.tts, &first(), &Speaker::named("v"), "Hello."));
        let seconds = audio::decode_mp3(&mp3.unwrap()).unwrap().seconds();
        assert!(length.contains(&seconds), "{seconds}");
        assert!(logs.iter().any(|(_, line)| line.contains(message) && line.contains("Hello.")), "{logs:?}");
        assert_eq!((tts.take_with_breaths(), tts.take_with_breaths()), (1, 0));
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

    #[test]
    fn each_server_gets_only_its_own_key() {
        let http = FakeHttp::new(Some((200, wav_answer())));
        let tts = fake_tts(http, Keys::from([("b".to_string(), "key-b".to_string())]));
        for name in ["tts", "b"] {
            let server = Server { name: name.into(), endpoint: format!("http://{name}/v1"), concurrency: 1 };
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
