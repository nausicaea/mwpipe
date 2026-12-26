//! The `Cloner` of mwpipe: it gives a reference to the TTS server as a LocalAI voice profile, as files in a
//! directory, or in each speech request (the three methods of `[cloning]`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::bail;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Context, Result, load_json, map_texts, save_json, write_atomic};

use super::{Cloner, Reference, Speaker};
use crate::voices::config::{Method, Server, VoiceConfig};
use crate::voices::tts::{Keys, LINE_FIELDS, auth_headers};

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
    /// The profiles on each server (read once): server endpoint -> voice -> profile ID.
    known: Mutex<HashMap<String, HashMap<String, String>>>,
    /// The profiles of the current group (`Cloner::new_group`): (server endpoint, file name).
    in_use: Mutex<HashSet<(String, String)>>,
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
    write_atomic(path, data)
}

impl<H: Http> HttpCloner<H> {
    pub fn with(http: H, keys: Keys, state_file: PathBuf) -> Self {
        HttpCloner { http, keys, state_file, known: Mutex::new(HashMap::new()), in_use: Mutex::new(HashSet::new()) }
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

    /// The profiles on the server: voice -> profile ID.
    fn server_profiles(&self, server: &Server) -> Result<HashMap<String, String>> {
        let mut known = lock(&self.known)?;
        if let Some(found) = known.get(&server.endpoint) {
            return Ok(found.clone());
        }
        let (status, body) = self.request(server, "GET", profiles_url(server), None)?;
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
            id: String,
            #[serde(default)]
            voice: String,
        }
        let list: List = serde_json::from_slice(&body)
            .map_err(|err| crate::util::Error::new(format!("the list of LocalAI voice profiles: {err}")))?;
        let found: HashMap<String, String> = list.data.into_iter().map(|p| (p.voice, p.id)).collect();
        known.insert(server.endpoint.clone(), found.clone());
        Ok(found)
    }

    /// Remove a profile from the server. `name` names it in the error. A profile that the server lost is not an error.
    /// `id` must be safe in a URL (`safe_id`).
    fn delete_profile(&self, server: &Server, id: &str, name: &str) -> Result<()> {
        let (status, body) = self.request(server, "DELETE", format!("{}/{id}", profiles_url(server)), None)?;
        if status >= 400 && status != 404 {
            bail!(
                "LocalAI on {} did not remove the voice profile {name} (HTTP {status}). {}",
                server.name,
                answer(&body)
            );
        }
        Ok(())
    }

    fn localai(&self, cfg: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker> {
        let name = reference.file_name();
        let mut state = self.load_state(cfg)?;
        lock(&self.in_use)?.insert((server.endpoint.clone(), name.clone()));
        if let Some(profile) =
            state.get(&server.endpoint).and_then(|p| p.get(&name)).filter(|p| p.hash == reference.hash)
            && self.server_profiles(server)?.contains_key(&profile.voice)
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
        let url = profiles_url(server);
        let (mut status, mut answer_body) = self.request(server, "POST", url.clone(), Some(body.clone()))?;
        // HTTP 409: the user of the key has no room for more profiles
        if status == 409 && self.make_room(server, &mut state)? {
            (status, answer_body) = self.request(server, "POST", url, Some(body))?;
        }
        if status == 409 {
            bail!(
                "LocalAI on {} makes no more voice profiles for the key of mwpipe (HTTP 409). {}\nmwpipe removed \
                 its profiles that it does not use now. Remove the other profiles of this user on the server, or \
                 set a lower max_profiles in [cloning] of voices.toml, then run the step again.",
                server.name,
                answer(&answer_body)
            );
        }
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

    /// Remove the profiles that mwpipe made on the server and that the current group does not use. Return
    /// false if there are none.
    fn make_room(&self, server: &Server, state: &mut BTreeMap<String, Profiles>) -> Result<bool> {
        let in_use = lock(&self.in_use)?.clone();
        let on_server = self.server_profiles(server)?;
        let Some(profiles) = state.get_mut(&server.endpoint) else { return Ok(false) };
        let unused: Vec<String> = profiles
            .keys()
            .filter(|name| !in_use.contains(&(server.endpoint.clone(), (*name).clone())))
            .cloned()
            .collect();
        let mut removed = 0;
        for name in &unused {
            let Some(profile) = profiles.remove(name) else { continue };
            // the server lost it, or the ID is not safe in a URL (LocalAI gives UUIDs)
            let Some(id) = on_server.get(&profile.voice).filter(|id| safe_id(id)) else { continue };
            self.delete_profile(server, id, name)?;
            if let Some(known) = lock(&self.known)?.get_mut(&server.endpoint) {
                known.remove(&profile.voice);
            }
            removed += 1;
        }
        save_json(&self.state_file, &*state)?;
        if removed > 0 {
            log::info!(
                "voices: removed {removed} LocalAI voice profiles of earlier groups on {}, to make room (max_profiles \
                 in [cloning])",
                server.name
            );
        }
        Ok(removed > 0)
    }
}

impl<H: Http> HttpCloner<H> {
    /// Remove all voice profiles that the key of mwpipe can see on the servers of `[tts]`, also the profiles that
    /// mwpipe did not make, and forget the profiles of mwpipe on these servers. A server that does not answer
    /// does not stop the others. Return the number of profiles (to remove, with `dry_run`).
    pub fn purge(&self, cfg: &VoiceConfig, dry_run: bool) -> Result<usize> {
        let mut state = self.load_state(cfg)?;
        let (mut total, mut errors) = (0, Vec::new());
        for server in &cfg.tts.servers {
            match self.purge_server(server, dry_run) {
                Ok(count) => {
                    total += count;
                    if !dry_run {
                        state.remove(&server.endpoint);
                    }
                }
                Err(err) => errors.push(err.to_string()),
            }
        }
        if !dry_run && self.state_file.is_file() {
            save_json(&self.state_file, &state)?;
        }
        if !errors.is_empty() {
            bail!("mwpipe did not remove all voice profiles:\n  {}", errors.join("\n  "));
        }
        Ok(total)
    }

    /// Remove all voice profiles on one server. Return their number.
    fn purge_server(&self, server: &Server, dry_run: bool) -> Result<usize> {
        let mut ids: Vec<String> = self.server_profiles(server)?.into_values().collect();
        ids.sort();
        if dry_run {
            log::info!("[dry-run] voices: would remove {} LocalAI voice profiles on {}", ids.len(), server.name);
            return Ok(ids.len());
        }
        let mut removed = 0;
        for id in &ids {
            if !safe_id(id) {
                log::warn!("voices: LocalAI on {} gives a profile ID that is not safe in a URL: {id:?}", server.name);
                continue;
            }
            self.delete_profile(server, id, id)?;
            removed += 1;
        }
        lock(&self.known)?.remove(&server.endpoint);
        log::info!("voices: removed {removed} LocalAI voice profiles on {}", server.name);
        Ok(removed)
    }
}

/// The voice profiles of a LocalAI server. This API is not below `/v1`, as the OpenAI API is.
fn profiles_url(server: &Server) -> String {
    let base = server.endpoint.strip_suffix("/v1").unwrap_or(&server.endpoint);
    format!("{base}/api/voice-profiles")
}

/// Return true if a profile ID is not empty and has only letters, digits, `-` and `_`.
fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    mutex.lock().map_err(|_| crate::util::Error::new("lock failed"))
}

/// The start of an error answer, for a message.
fn answer(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect::<String>().trim().to_string()
}

impl<H: Http> Cloner for HttpCloner<H> {
    fn new_group(&self) {
        if let Ok(mut in_use) = self.in_use.lock() {
            in_use.clear();
        }
    }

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
                let fill_all = |value| map_texts(value, &|text| fill(text, reference));
                let fields: Map<_, _> = cloning.fields.iter().map(|(k, v)| (k.clone(), fill_all(v))).collect();
                let audio_cpp = LINE_FIELDS.iter().all(|field| fields.contains_key(*field));
                let frames_per_letter = reference.frames_per_letter().filter(|_| audio_cpp);
                Ok(Speaker { voice: fill(&cloning.voice, reference), fields, frames_per_letter })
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

    /// A request: (method, URL).
    type Key = (String, String);

    /// An `Http` that answers each (method, URL) with a status and a body, and records the requests.
    #[derive(Default)]
    pub struct FakeServer {
        pub answers: HashMap<Key, (u16, String)>,
        /// Answers that come before `answers`, one for each request.
        pub first: Mutex<HashMap<Key, Vec<(u16, String)>>>,
        pub sent: Mutex<Vec<(String, String, Option<Value>)>>,
    }

    impl Http for FakeServer {
        fn send(&self, request: Request) -> Result<Response> {
            let body = crate::testutil::json_body(&request.body);
            self.sent.lock().unwrap().push((request.method.clone(), request.url.clone(), body));
            let key = (request.method, request.url);
            let queued = self.first.lock().unwrap().get_mut(&key).filter(|q| !q.is_empty()).map(|q| q.remove(0));
            let (status, text) =
                queued.or_else(|| self.answers.get(&key).cloned()).unwrap_or((404, "not found".into()));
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

    const FULL: &str =
        r#"{"error":{"code":409,"message":"voice profile limit reached: at most 20 profiles per user"}}"#;

    /// HTTP 409: mwpipe removes its profiles that the group does not use, then makes the profile again.
    /// `group`: the reference of the old profile is in the current group.
    #[rstest]
    #[case::room_from_an_earlier_group(false, None)]
    #[case::no_room(true, Some("set a lower max_profiles"))]
    fn a_full_server_gets_room_from_earlier_groups(dir: TempDir, #[case] group: bool, #[case] error: Option<&str>) {
        let state = dir.path().join("voice-profiles.json");
        touch(&state, br#"{"http://tts:8080/v1": {"old": {"hash": "h0", "voice": "localai://voice-profiles/7"}}}"#);
        let mut fake = server(r#"{"id": "7", "voice": "localai://voice-profiles/7"}"#);
        let url = "http://tts:8080/api/voice-profiles".to_string();
        fake.first.lock().unwrap().insert(("POST".into(), url.clone()), vec![(409, FULL.into())]);
        fake.answers.insert(("DELETE".into(), format!("{url}/7")), (204, String::new()));
        let cloner = HttpCloner::with(fake, keys(), state.clone());
        let old = Reference { name: "old".into(), hash: "h0".into(), ..reference() };
        cloner.new_group();
        if group {
            assert_eq!(cloner.speaker(&cfg(""), &first(), &old).unwrap().voice, "localai://voice-profiles/7");
        }
        let result = cloner.speaker(&cfg(""), &first(), &reference());
        let deleted = cloner.http.sent.lock().unwrap().iter().any(|(method, _, _)| method == "DELETE");
        let saved: Value = serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        match error {
            None => {
                assert_eq!(result.unwrap().voice, "localai://voice-profiles/9");
                assert!(deleted);
                assert!(saved["http://tts:8080/v1"].get("old").is_none(), "{saved}");
            }
            Some(message) => {
                let err = result.unwrap_err().to_string();
                assert!(err.contains("HTTP 409") && err.contains(message), "{err}");
                assert!(!deleted && saved["http://tts:8080/v1"].get("old").is_some());
            }
        }
    }

    /// Two servers with two profiles each, the state of both servers and of a server that is not in `[tts]`.
    fn two_full_servers(state: &Path) -> (VoiceConfig, FakeServer) {
        touch(state, br#"{"http://tts:8080/v1": {"a": {"hash": "h", "voice": "v7"}}, "http://old/v1": {}}"#);
        let cfg = VoiceConfig::parse(
            "[tts]\nendpoint = \"http://tts:8080/v1\"\n[[tts.servers]]\nendpoint = \"http://b:8080/v1\"\n",
        )
        .unwrap();
        let mut fake = FakeServer::default();
        for base in ["http://tts:8080", "http://b:8080"] {
            fake.add(base, r#"{"id": "7", "voice": "v7"}, {"id": "8", "voice": "mine"}"#, "9");
            for id in ["7", "8"] {
                fake.answers.insert(("DELETE".into(), format!("{base}/api/voice-profiles/{id}")), (204, String::new()));
            }
        }
        (cfg, fake)
    }

    #[rstest]
    #[case::purge(false, 4)]
    #[case::dry_run(true, 0)]
    fn purge_removes_all_profiles_of_all_servers(dir: TempDir, #[case] dry_run: bool, #[case] deletes: usize) {
        let state = dir.path().join("voice-profiles.json");
        let (cfg, fake) = two_full_servers(&state);
        let cloner = HttpCloner::with(fake, keys(), state.clone());
        assert_eq!(cloner.purge(&cfg, dry_run).unwrap(), 4);
        let sent = cloner.http.sent.lock().unwrap();
        assert_eq!(sent.iter().filter(|(method, _, _)| method == "DELETE").count(), deletes);
        let saved: Value = serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(saved.get("http://tts:8080/v1").is_some(), dry_run, "{saved}");
        assert!(saved.get("http://old/v1").is_some(), "other servers stay: {saved}");
    }

    #[rstest]
    fn purge_continues_after_a_server_that_does_not_answer(dir: TempDir) {
        let state = dir.path().join("voice-profiles.json");
        let (cfg, mut fake) = two_full_servers(&state);
        fake.answers.insert(("GET".into(), "http://tts:8080/api/voice-profiles".into()), (401, "no key".into()));
        let cloner = HttpCloner::with(fake, keys(), state.clone());
        let err = cloner.purge(&cfg, false).unwrap_err().to_string();
        assert!(err.contains("HTTP 401"), "{err}");
        let sent = cloner.http.sent.lock().unwrap();
        assert!(sent.iter().all(|(method, url, _)| method != "DELETE" || url.starts_with("http://b:8080")));
        assert_eq!(sent.iter().filter(|(method, _, _)| method == "DELETE").count(), 2);
        let saved: Value = serde_json::from_str(&fs::read_to_string(&state).unwrap()).unwrap();
        assert!(saved.get("http://tts:8080/v1").is_some(), "the profiles stay known: {saved}");
    }

    #[rstest]
    #[case::uuid("0b6c-4f1e_9", true)]
    #[case::empty("", false)]
    #[case::path("../users", false)]
    #[case::query("7?all=1", false)]
    fn only_safe_ids_go_into_a_url(#[case] id: &str, #[case] expected: bool) {
        assert_eq!(safe_id(id), expected);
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

    /// Only audio.cpp gets the speed correction: it has both fields of the clip.
    #[rstest]
    #[case::audio_cpp("voice_ref = \"{audio_base64}\"\nreference_text = \"{text}\"", Some(4.2 * 25.0 / 10.7))]
    #[case::no_words("voice_ref = \"{audio_base64}\"", None)]
    #[case::other_server("ref_audio = \"{audio_base64}\"\nref_text = \"{text}\"", None)]
    fn inline_gives_the_frames_of_the_clip(#[case] fields: &str, #[case] expected: Option<f64>) {
        let cfg = cfg(&format!("method = \"inline\"\n[cloning.fields]\n{fields}"));
        let cloner = HttpCloner::with(FakeServer::default(), Keys::new(), PathBuf::from("unused"));
        let found = cloner.speaker(&cfg, &first(), &reference()).unwrap().frames_per_letter;
        assert_eq!(found.map(|f| (f * 1000.0).round()), expected.map(|f| (f * 1000.0).round()));
    }

    #[test]
    fn inline_fills_the_texts_in_tables_and_lists() {
        let cfg = cfg("method = \"inline\"\n[cloning.fields]\nspeed = 1.5\nlist = [\"{name}\", true]\n\
             voice_ref = { type = \"base64\", data = \"{audio_base64}\", more = { words = \"{text}\" } }");
        let cloner = HttpCloner::with(FakeServer::default(), Keys::new(), PathBuf::from("unused"));
        let speaker = cloner.speaker(&cfg, &first(), &reference()).unwrap();
        let expected = serde_json::json!({
            "speed": 1.5,
            "list": ["dark-elf-m", true],
            "voice_ref": {"type": "base64", "data": "UklGRi1kYXRh", "more": {"words": "Hello there."}},
        });
        assert_eq!(Value::Object(speaker.fields), expected);
    }
}
