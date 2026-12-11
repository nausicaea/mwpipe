//! The `Cloner` of mwpipe: it gives a reference to the TTS server as a LocalAI voice profile, as files in a
//! directory, or in each speech request (the three methods of `[cloning]`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Context, Result, load_json, save_json};

use super::{Cloner, Reference, Speaker};
use crate::voices::config::{Method, Server, VoiceConfig};
use crate::voices::generate::{Keys, auth_headers};

/// A LocalAI profile that mwpipe made (state/voice-profiles.json).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Profile {
    hash: String,
    voice: String,
}

/// The profiles of one server: file name -> profile.
type Profiles = BTreeMap<String, Profile>;

/// state/voice-profiles.json. Up to mwpipe 1.6, the file had the profiles of the one server of `[tts]`.
#[derive(Deserialize)]
#[serde(untagged)]
enum ProfileState {
    /// Server endpoint -> its profiles.
    Servers(BTreeMap<String, Profiles>),
    /// The profiles of the first server of `[tts]` (the old file).
    Single(Profiles),
}

/// The `Cloner` of mwpipe: the three methods of `[cloning]`.
pub struct HttpCloner<H: Http = UreqHttp> {
    http: H,
    keys: Keys,
    /// The LocalAI profiles that mwpipe made: server endpoint -> file name -> profile.
    state_file: PathBuf,
    /// The voices of the profiles on each server (read once): server endpoint -> voices.
    known: Mutex<HashMap<String, HashSet<String>>>,
}

impl HttpCloner {
    pub fn new(keys: Keys, state_file: PathBuf) -> Self {
        HttpCloner::with(UreqHttp::new(), keys, state_file)
    }
}

/// Replace `{name}`, `{text}` and `{audio_base64}` in a template.
fn fill(template: &str, reference: &Reference) -> String {
    let mut out = template.replace("{name}", &reference.file_name()).replace("{text}", &reference.text);
    if out.contains("{audio_base64}") {
        out = out.replace("{audio_base64}", &base64::engine::general_purpose::STANDARD.encode(&reference.wav));
    }
    out
}

/// Write a file only if its contents are different. Thus the server does not see a changed file for nothing.
fn write_if_changed(path: &Path, data: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|old| old == data) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data).ctx(&tmp)?;
    fs::rename(&tmp, path).ctx(path)
}

impl<H: Http> HttpCloner<H> {
    pub fn with(http: H, keys: Keys, state_file: PathBuf) -> Self {
        HttpCloner { http, keys, state_file, known: Mutex::new(HashMap::new()) }
    }

    /// The profiles of all servers. The old file (one server) belongs to the first server of `[tts]`.
    fn load_state(&self, cfg: &VoiceConfig) -> Result<BTreeMap<String, Profiles>> {
        Ok(match load_json::<ProfileState>(&self.state_file)? {
            None => BTreeMap::new(),
            Some(ProfileState::Servers(servers)) => servers,
            Some(ProfileState::Single(profiles)) => BTreeMap::from([(cfg.tts.endpoint.clone(), profiles)]),
        })
    }

    fn request(&self, server: &Server, method: &str, url: String, body: Option<Value>) -> Result<(u16, Vec<u8>)> {
        let mut headers = auth_headers(&self.keys, server);
        if body.is_some() {
            headers.push(("content-type".into(), "application/json".into()));
        }
        let body = body.map_or(Body::Empty, |b| Body::Bytes(b.to_string().into_bytes()));
        let response =
            self.http.send(Request { method: method.into(), url, headers, body, timeout: Duration::from_secs(120) })?;
        let status = response.status;
        Ok((status, response.read_all()?))
    }

    /// The voices of the profiles on the server.
    fn server_profiles(&self, server: &Server, base: &str) -> Result<HashSet<String>> {
        let mut known = self.known.lock().map_err(|_| crate::util::Error::new("lock failed"))?;
        if let Some(found) = known.get(&server.endpoint) {
            return Ok(found.clone());
        }
        let (status, body) = self.request(server, "GET", format!("{base}/api/voice-profiles"), None)?;
        if status >= 400 {
            bail!("LocalAI on {} did not list its voice profiles (HTTP {status}). {}", server.name, answer(&body));
        }
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            data: Vec<Listed>,
        }
        #[derive(Deserialize)]
        struct Listed {
            #[serde(default)]
            voice: String,
        }
        let list: List = serde_json::from_slice(&body)
            .map_err(|err| crate::util::Error::new(format!("the list of LocalAI voice profiles: {err}")))?;
        let found: HashSet<String> = list.data.into_iter().map(|p| p.voice).collect();
        known.insert(server.endpoint.clone(), found.clone());
        Ok(found)
    }

    fn localai(&self, cfg: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker> {
        let base = server.endpoint.strip_suffix("/v1").unwrap_or(&server.endpoint);
        let name = reference.file_name();
        let mut state = self.load_state(cfg)?;
        if let Some(profile) =
            state.get(&server.endpoint).and_then(|p| p.get(&name)).filter(|p| p.hash == reference.hash)
            && self.server_profiles(server, base)?.contains(&profile.voice)
        {
            return Ok(Speaker::named(&profile.voice));
        }
        let body = serde_json::json!({
            "name": format!("mwpipe {name}"),
            "description": "Made by mwpipe from the voice files of the game",
            "transcript": reference.text,
            "audio_base64": base64::engine::general_purpose::STANDARD.encode(&reference.wav),
            "consent_confirmed": true,
        });
        let (status, answer_body) = self.request(server, "POST", format!("{base}/api/voice-profiles"), Some(body))?;
        if status >= 400 {
            bail!(
                "LocalAI on {} did not make the voice profile {name} (HTTP {status}). {}",
                server.name,
                answer(&answer_body)
            );
        }
        #[derive(Deserialize)]
        struct Made {
            voice: String,
        }
        let made: Made = serde_json::from_slice(&answer_body)
            .map_err(|err| crate::util::Error::new(format!("the answer of LocalAI for {name}: {err}")))?;
        log::info!("voices: made the LocalAI voice profile {name} on {} ({:.1} s)", server.name, reference.seconds);
        let profile = Profile { hash: reference.hash.clone(), voice: made.voice.clone() };
        state.entry(server.endpoint.clone()).or_default().insert(name, profile);
        save_json(&self.state_file, &state)?;
        Ok(Speaker::named(&made.voice))
    }
}

/// The start of an error answer, for a message.
fn answer(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect::<String>().trim().to_string()
}

impl<H: Http> Cloner for HttpCloner<H> {
    fn speaker(&self, cfg: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker> {
        let cloning = &cfg.cloning;
        match cloning.method {
            Method::Localai => self.localai(cfg, server, reference),
            Method::Directory => {
                let Some(dir) = &cloning.directory else { bail!("set directory in [cloning]") };
                fs::create_dir_all(dir).ctx(dir)?;
                let name = reference.file_name();
                write_if_changed(&dir.join(format!("{name}.wav")), &reference.wav)?;
                write_if_changed(&dir.join(format!("{name}.txt")), reference.text.as_bytes())?;
                Ok(Speaker::named(&fill(&cloning.voice, reference)))
            }
            Method::Inline => {
                let fields =
                    cloning.fields.iter().map(|(k, v)| (k.clone(), Value::String(fill(v, reference)))).collect();
                Ok(Speaker { voice: fill(&cloning.voice, reference), fields })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::Response;
    use crate::testutil::{dir, touch};
    use rstest::rstest;
    use tempfile::TempDir;

    /// An `Http` that answers each (method, URL) with a status and a body, and records the requests.
    #[derive(Default)]
    pub struct FakeServer {
        pub answers: HashMap<(String, String), (u16, String)>,
        pub sent: Mutex<Vec<(String, String, Option<Value>)>>,
    }

    impl Http for FakeServer {
        fn send(&self, request: Request) -> Result<Response> {
            let body = match &request.body {
                Body::Bytes(b) => serde_json::from_slice(b).ok(),
                _ => None,
            };
            self.sent.lock().unwrap().push((request.method.clone(), request.url.clone(), body));
            let (status, text) =
                self.answers.get(&(request.method, request.url)).cloned().unwrap_or((404, "not found".into()));
            Ok(Response { status, body: Box::new(std::io::Cursor::new(text.into_bytes())) })
        }
    }

    fn reference() -> Reference {
        Reference {
            name: "dark elf/m".into(),
            wav: b"RIFF-data".to_vec(),
            text: "Hello there.".into(),
            seconds: 4.0,
            hash: "h1".into(),
        }
    }

    fn cfg(cloning: &str) -> VoiceConfig {
        VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://tts:8080/v1\"\n[cloning]\n{cloning}\n")).unwrap()
    }

    fn server(listed: &str) -> FakeServer {
        let mut fake = FakeServer::default();
        fake.add("http://tts:8080", listed, "9");
        fake
    }

    impl FakeServer {
        /// A LocalAI at `base` that lists the voices `listed` and makes the profile `made`.
        fn add(&mut self, base: &str, listed: &str, made: &str) {
            let url = format!("{base}/api/voice-profiles");
            self.answers.insert(("GET".into(), url.clone()), (200, format!("{{\"data\": [{listed}]}}")));
            let answer = format!("{{\"id\": \"{made}\", \"voice\": \"localai://voice-profiles/{made}\"}}");
            self.answers.insert(("POST".into(), url), (201, answer));
        }
    }

    /// The first server of `cfg`.
    fn first() -> Server {
        cfg("").tts.servers[0].clone()
    }

    fn keys() -> Keys {
        Keys::from([("tts".to_string(), "k".to_string())])
    }

    #[rstest]
    fn localai_makes_a_profile_once(dir: TempDir) {
        let state = dir.path().join("voice-profiles.json");
        let cloner = HttpCloner::with(server(""), keys(), state.clone());
        let speaker = cloner.speaker(&cfg(""), &first(), &reference()).unwrap();
        assert_eq!(speaker, Speaker::named("localai://voice-profiles/9"));
        let sent = cloner.http.sent.lock().unwrap().clone();
        let (method, url, body) = &sent[0];
        assert_eq!((method.as_str(), url.as_str()), ("POST", "http://tts:8080/api/voice-profiles"));
        let body = body.as_ref().unwrap();
        assert_eq!(
            (body["transcript"].as_str(), body["consent_confirmed"].as_bool()),
            (Some("Hello there."), Some(true))
        );
        assert_eq!(body["audio_base64"], "UklGRi1kYXRh");

        // the next run finds the profile on the server, and makes no new one
        let cloner =
            HttpCloner::with(server("{\"voice\": \"localai://voice-profiles/9\"}"), Keys::new(), state.clone());
        assert_eq!(cloner.speaker(&cfg(""), &first(), &reference()).unwrap().voice, "localai://voice-profiles/9");
        assert!(cloner.http.sent.lock().unwrap().iter().all(|(method, _, _)| method == "GET"));

        // a profile that is not on the server now, or a changed clip, gives a new profile
        for (listed, hash) in [("", "h1"), ("{\"voice\": \"localai://voice-profiles/9\"}", "h2")] {
            let cloner = HttpCloner::with(server(listed), Keys::new(), state.clone());
            let changed = Reference { hash: hash.into(), ..reference() };
            cloner.speaker(&cfg(""), &first(), &changed).unwrap();
            assert!(cloner.http.sent.lock().unwrap().iter().any(|(method, _, _)| method == "POST"));
        }
    }

    #[rstest]
    fn each_server_gets_its_own_profile(dir: TempDir) {
        let state = dir.path().join("voice-profiles.json");
        let cfg = VoiceConfig::parse(
            "[tts]\nendpoint = \"http://tts:8080/v1\"\n[[tts.servers]]\nendpoint = \"http://b:8080/v1\"\n",
        )
        .unwrap();
        let mut fake = server("");
        fake.add("http://b:8080", "", "4");
        let cloner = HttpCloner::with(fake, keys(), state.clone());
        let voices: Vec<String> =
            cfg.tts.servers.iter().map(|s| cloner.speaker(&cfg, s, &reference()).unwrap().voice).collect();
        assert_eq!(voices, ["localai://voice-profiles/9", "localai://voice-profiles/4"]);
        let saved: serde_json::Value = serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(saved["http://b:8080/v1"]["dark-elf-m"]["voice"], "localai://voice-profiles/4");
        assert_eq!(saved["http://tts:8080/v1"]["dark-elf-m"]["voice"], "localai://voice-profiles/9");
    }

    #[rstest]
    fn the_old_profile_file_belongs_to_the_first_server(dir: TempDir) {
        let state = dir.path().join("voice-profiles.json");
        touch(&state, br#"{"dark-elf-m": {"hash": "h1", "voice": "localai://voice-profiles/7"}}"#);
        let cloner = HttpCloner::with(server(r#"{"voice": "localai://voice-profiles/7"}"#), keys(), state);
        assert_eq!(cloner.speaker(&cfg(""), &first(), &reference()).unwrap().voice, "localai://voice-profiles/7");
        assert!(cloner.http.sent.lock().unwrap().iter().all(|(method, _, _)| method == "GET"));
    }

    #[rstest]
    fn localai_error_is_reported(dir: TempDir) {
        let mut fake = server("");
        fake.answers.insert(
            ("POST".into(), "http://tts:8080/api/voice-profiles".into()),
            (400, "voice reference must be a PCM WAV file".into()),
        );
        let cloner = HttpCloner::with(fake, Keys::new(), dir.path().join("s.json"));
        let err = cloner.speaker(&cfg(""), &first(), &reference()).unwrap_err().to_string();
        assert!(err.contains("HTTP 400") && err.contains("PCM WAV"), "{err}");
    }

    #[rstest]
    fn directory_writes_the_clip(dir: TempDir) {
        let refs = dir.path().join("refs");
        let cfg = cfg(&format!("method = \"directory\"\ndirectory = {:?}\nvoice = \"voices/{{name}}.wav\"", refs));
        let cloner = HttpCloner::with(FakeServer::default(), Keys::new(), dir.path().join("s.json"));
        assert_eq!(cloner.speaker(&cfg, &first(), &reference()).unwrap(), Speaker::named("voices/dark-elf-m.wav"));
        assert_eq!(fs::read(refs.join("dark-elf-m.wav")).unwrap(), b"RIFF-data");
        assert_eq!(fs::read_to_string(refs.join("dark-elf-m.txt")).unwrap(), "Hello there.");
        assert!(cloner.http.sent.lock().unwrap().is_empty());
    }

    #[test]
    fn inline_fills_the_fields() {
        let cfg = cfg(
            "method = \"inline\"\n[cloning.fields]\nref_audio = \"data:audio/wav;base64,{audio_base64}\"\nref_text = \"{text}\"",
        );
        let cloner = HttpCloner::with(FakeServer::default(), Keys::new(), PathBuf::from("unused"));
        let speaker = cloner.speaker(&cfg, &first(), &reference()).unwrap();
        assert_eq!(speaker.voice, "dark-elf-m");
        assert_eq!(speaker.fields["ref_audio"], "data:audio/wav;base64,UklGRi1kYXRh");
        assert_eq!(speaker.fields["ref_text"], "Hello there.");
    }
}
