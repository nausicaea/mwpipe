//! Clone the voices of the original game (the voice `original` in voices.toml).
//!
//! 1. `find_clips`: the voiced lines of the game, with their sound files and their words. A line with an
//!    actor condition, or a `Say` in the script of one actor, belongs to that actor. A line with a race and sex
//!    condition belongs to that race and sex.
//! 2. `build`: decode some of these clips and join them into one WAV reference, with the words as the
//!    transcript.
//! 3. `Cloner`: give the reference to the TTS service (a LocalAI profile, a directory, or the request itself),
//!    and return the voice for the speech requests.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::bail;
use crate::bsa;
use crate::nexus::{Body, Http, Request, UreqHttp};
use crate::util::{Context, Result, game_path, hex, load_json, resolve_ci, save_json};

use super::audio::{self, Pcm, RATE};
use super::config::{Method, Server, VoiceConfig};
use super::generate::{Keys, auth_headers};
use super::norm;
use super::records::{Kind, LoadOrder, Sex};

/// A reference is not usable if it is shorter than this, in seconds.
pub const MIN_SECONDS: f32 = 3.0;
/// A reference can be this much longer than `reference_seconds`.
const SLACK_SECONDS: f32 = 2.0;
/// Clips shorter than this are cries and breaths, not speech.
const MIN_CLIP_SECONDS: f32 = 0.8;
/// A clip must have this many words.
const MIN_WORDS: usize = 3;
/// The silence between two clips, in seconds.
const GAP_SECONDS: f32 = 0.25;
/// The environment variable that gives the consent to clone voices.
pub const CONSENT_VAR: &str = "VOICE_CLONING_CONSENT";

/// `Say` in a script: an optional target, the sound file and the words.
static SAY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?im)^[ \t]*(?:(?:"([^"\r\n]+)"|([A-Za-z0-9_]+))[ \t]*->[ \t]*)?say\b[ \t]*,?[ \t]*"([^"\r\n]+)"[ \t]*,?[ \t]*"([^"\r\n]*)""#,
    )
    .unwrap()
});

/// One voiced line of the game. The order puts the best clips first (`rank`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Clip {
    /// Lower is better: how well the line shows the normal speaking voice (`topic_rank`).
    pub rank: u8,
    /// The sound file, relative to `Sound`, in lower case with `/`.
    pub sound: String,
    pub text: String,
}

/// The name of a reference: the actor ID, or "race/sex".
pub fn group_name(race: &str, sex: &str) -> String {
    format!("{race}/{sex}")
}

/// A name for files and server profiles: lower case, only letters, digits, `_` and `-`.
pub fn file_name(name: &str) -> String {
    name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' }).collect()
}

/// The rank of a voiced topic, or None if its lines do not show the normal speaking voice. The greetings are the
/// best. Intruder, thief and alarm lines are louder, attack and flee lines are shouts. Hit lines are cries of
/// pain and idle lines are quiet mumbling: a clone of them sounds wrong. A topic of a mod gets the middle rank.
fn topic_rank(topic: &str) -> Option<u8> {
    match topic {
        "hello" => Some(0),
        "hit" | "idle" => None,
        "attack" | "flee" => Some(3),
        _ => Some(2),
    }
}

/// The rank of a `Say` in a script: usually a normal line of a quest.
const SAY_RANK: u8 = 1;

fn usable(sound: &str, text: &str, rank: u8) -> Option<Clip> {
    let sound = game_path(sound.trim());
    let text = norm(text);
    let ok = sound.ends_with(".mp3") && !text.contains('%') && text.split(' ').count() >= MIN_WORDS;
    ok.then_some(Clip { rank, sound, text })
}

/// Sort the clips (the best first) and remove the second clip of a sound file.
fn sort_clips(list: &mut Vec<Clip>) {
    list.sort();
    let mut seen = HashSet::new();
    list.retain(|clip| seen.insert(clip.sound.clone()));
}

/// The voiced lines of the load order for each reference name (an actor ID, or "race/sex").
pub fn find_clips(order: &LoadOrder) -> BTreeMap<String, Vec<Clip>> {
    let mut clips: BTreeMap<String, Vec<Clip>> = BTreeMap::new();
    for info in order.infos.values().filter(|i| i.kind == Kind::Voice && !i.sound.is_empty()) {
        let name = if !info.actor.is_empty() {
            info.actor.clone()
        } else if let (false, Some(sex)) = (info.race.is_empty(), info.sex) {
            group_name(&info.race, sex.dir())
        } else {
            continue;
        };
        let Some(rank) = topic_rank(&info.topic) else { continue };
        clips.entry(name).or_default().extend(usable(&info.sound, &info.text, rank));
    }
    let mut owners: HashMap<&str, Vec<&str>> = HashMap::new();
    for (actor, script) in &order.actor_scripts {
        owners.entry(script.as_str()).or_default().push(actor.as_str());
    }
    for (script, text) in &order.scripts {
        for say in SAY.captures_iter(text) {
            let target = say.get(1).or_else(|| say.get(2)).map(|m| m.as_str().to_lowercase());
            let actor = match (target, owners.get(script.as_str())) {
                (Some(target), _) if target != "player" => target,
                (None, Some(list)) if list.len() == 1 => list[0].to_string(),
                _ => continue, // the player, or a script of more than one actor
            };
            if order.npcs.contains_key(&actor) || order.creatures.contains(&actor) {
                clips.entry(actor).or_default().extend(usable(&say[3], &say[4], SAY_RANK));
            }
        }
    }
    clips.values_mut().for_each(sort_clips);
    clips.retain(|_, list| !list.is_empty());
    clips
}

/// The clips of a hand-picked reference (`[cloning.references]`): the voiced lines with these sound files, in this
/// order. A file can be a line of any voice. Return the files that are not a usable voiced line of `clips`.
pub fn pick(clips: &BTreeMap<String, Vec<Clip>>, files: &[String]) -> std::result::Result<Vec<Clip>, Vec<String>> {
    let by_sound: HashMap<&str, &Clip> = clips.values().flatten().map(|c| (c.sound.as_str(), c)).collect();
    let (found, unknown): (Vec<_>, Vec<_>) = files.iter().partition(|f| by_sound.contains_key(f.as_str()));
    if !unknown.is_empty() {
        return Err(unknown.into_iter().cloned().collect());
    }
    Ok(found.into_iter().map(|f| by_sound[f.as_str()].clone()).collect())
}

/// Join the clips of the copies of one character. A quest can use more than one actor ID for one character (for
/// example `svenja snow-song` and `svenja_outside`). NPCs with clips and the same name, race and sex are copies:
/// their clips go to the first ID. Return each other ID with the first ID.
pub fn merge_copies(order: &LoadOrder, clips: &mut BTreeMap<String, Vec<Clip>>) -> BTreeMap<String, String> {
    let mut characters: BTreeMap<(String, &str, Sex), Vec<&str>> = BTreeMap::new();
    for name in clips.keys() {
        let Some(npc) = order.npcs.get(name).filter(|n| !n.name.trim().is_empty()) else { continue };
        characters.entry((npc.name.trim().to_lowercase(), &npc.race, npc.sex)).or_default().push(name);
    }
    let mut aliases = BTreeMap::new();
    for ids in characters.into_values().filter(|ids| ids.len() > 1) {
        for id in &ids[1..] {
            aliases.insert(id.to_string(), ids[0].to_string()); // the keys of a BTreeMap are sorted
        }
    }
    for (copy, first) in &aliases {
        let moved = clips.remove(copy).unwrap_or_default();
        let list = clips.entry(first.clone()).or_default();
        list.extend(moved);
        sort_clips(list);
    }
    aliases
}

/// The sound files of the data directories and the BSAs. Loose files have priority over BSAs, and later
/// directories and archives have priority over earlier ones.
pub struct Sounds {
    data_dirs: Vec<PathBuf>,
    archived: HashMap<String, (PathBuf, bsa::Entry)>,
}

impl Sounds {
    pub fn new(data_dirs: &[PathBuf], archives: &[PathBuf]) -> Sounds {
        let mut archived = HashMap::new();
        for archive in archives {
            for entry in bsa::entries(archive) {
                let name = game_path(&entry.name);
                if let Some(sound) = name.strip_prefix("sound/") {
                    archived.insert(sound.to_string(), (archive.clone(), entry));
                }
            }
        }
        Sounds { data_dirs: data_dirs.to_vec(), archived }
    }

    /// The contents of a sound file (relative to `Sound`, lower case), or None if no data directory has it.
    pub fn read(&self, sound: &str) -> Option<Result<Vec<u8>>> {
        let rel = format!("sound/{sound}");
        if let Some(path) = self.data_dirs.iter().rev().find_map(|d| resolve_ci(d, &rel).filter(|p| p.is_file())) {
            return Some(fs::read(&path).ctx(&path));
        }
        self.archived.get(sound).map(|(archive, entry)| bsa::read(archive, entry))
    }
}

/// A reference clip for one voice.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    /// The actor ID, or "race/sex".
    pub name: String,
    /// 16-bit PCM mono WAV, 24 kHz.
    pub wav: Vec<u8>,
    /// The words of the clip.
    pub text: String,
    pub seconds: f32,
    /// The SHA-256 of the clip and its words. The cache keys of the lines use it.
    pub hash: String,
}

impl Reference {
    /// The name for files and server profiles.
    pub fn file_name(&self) -> String {
        file_name(&self.name)
    }
}

/// Join clips into one reference of about `seconds` seconds. Skip the clips that are missing or that the code
/// cannot decode. Return None if the clips give less than `MIN_SECONDS`.
pub fn build(name: &str, clips: &[Clip], sounds: &Sounds, seconds: f32) -> Option<Reference> {
    let (mut samples, mut texts, mut total) = (Vec::new(), Vec::new(), 0f32);
    for clip in clips {
        if total >= seconds {
            break;
        }
        let Some(data) = sounds.read(&clip.sound) else {
            log::debug!("voices: reference {name}: no data directory has {}", clip.sound);
            continue;
        };
        let pcm = match data.and_then(|data| audio::decode_mp3(&data)) {
            Ok(pcm) => audio::resample(&pcm, RATE),
            Err(err) => {
                log::debug!("voices: reference {name}: skipping {}: {err}", clip.sound);
                continue;
            }
        };
        if pcm.seconds() < MIN_CLIP_SECONDS || total + pcm.seconds() > seconds + SLACK_SECONDS {
            continue;
        }
        if !samples.is_empty() {
            samples.extend(std::iter::repeat_n(0.0, (GAP_SECONDS * RATE as f32) as usize));
        }
        samples.extend(pcm.samples);
        texts.push(clip.text.as_str());
        total = samples.len() as f32 / RATE as f32;
    }
    if total < MIN_SECONDS {
        return None;
    }
    let wav = audio::wav(&Pcm { rate: RATE, samples });
    let text = texts.join(" ");
    let mut digest = Sha256::new();
    digest.update(&wav);
    digest.update([0]);
    digest.update(text.as_bytes());
    Some(Reference { name: name.to_string(), wav, text, seconds: total, hash: hex(&digest.finalize()) })
}

/// The voice of the speech requests for one reference: the `voice` value and more JSON fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Speaker {
    pub voice: String,
    pub fields: Map<String, Value>,
}

impl Speaker {
    pub fn named(voice: &str) -> Speaker {
        Speaker { voice: voice.to_string(), fields: Map::new() }
    }
}

/// Gives references to the TTS service. Tests replace it.
pub trait Cloner {
    /// The speaker of a reference on one server.
    fn speaker(&self, cfg: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker>;
}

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

/// Return true if the value of `VOICE_CLONING_CONSENT` gives the consent.
pub fn consent_given(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_lowercase().as_str(), "yes" | "true" | "1"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bsa::tests::bsa_with;
    use crate::nexus::Response;
    use crate::testutil::record;
    use crate::testutil::{dir, touch};
    use crate::voices::audio::tests::TONE;
    use crate::voices::records::read_load_order;
    use crate::voices::records::tests::{dial, info, npc, plugin, script, z};
    use rstest::rstest;
    use tempfile::TempDir;

    fn load(dir: &Path, records: &[Vec<u8>]) -> LoadOrder {
        read_load_order(&[plugin(&dir.join("a.esm"), records)]).unwrap()
    }

    #[rstest]
    fn clips_of_races_actors_and_scripts(dir: TempDir) {
        let order = load(
            dir.path(),
            &[
                npc("vivec_god", "Dark Elf", false, "", ""),
                npc("yagrum", "Dwemer", false, "", ""),
                npc("twin_a", "Nord", false, "", ""),
                record(b"NPC_", &[(b"NAME", &z("yagrum")), (b"RNAM", &z("Dwemer")), (b"SCRI", &z("YagrumScript"))]),
                dial("Hello", 1),
                info("1", "Hello there, outlander.", 0, &[(b"RNAM", "Dark Elf"), (b"SNAM", "Vo\\d\\m\\Hlo_DM001.mp3")]),
                info("2", "What do you want?", 1, &[(b"RNAM", "Dark Elf"), (b"SNAM", "Vo\\d\\f\\Hlo_DF001.mp3")]),
                info("3", "Hmm.", 0, &[(b"RNAM", "Dark Elf"), (b"SNAM", "Vo\\d\\m\\Hlo_DM002.mp3")]), // too short
                info("4", "Hello %PCName, my friend.", 0, &[(b"RNAM", "Nord"), (b"SNAM", "Vo\\n\\m\\a.mp3")]), // macro
                info("5", "I am the god of this land.", -1, &[(b"ONAM", "Vivec_God"), (b"SNAM", "Vo\\Misc\\Viv1.mp3")]),
                info("6", "A line with no file at all.", 0, &[(b"RNAM", "Nord")]),
                dial("greeting 0", 2),
                info("7", "Not voiced in the game.", 0, &[(b"RNAM", "Nord"), (b"SNAM", "Vo\\n\\m\\b.mp3")]),
                script(
                    "YagrumScript",
                    "begin YagrumScript\nSay \"Vo\\Misc\\Yagrum_1.mp3\" \"I am the last of my kind.\"\nend",
                ),
                script(
                    "Shared",
                    "\"twin_a\"->Say, \"Vo\\Misc\\twin.mp3\", \"We are two of us.\"\nplayer->say \"x.mp3\" \"No, not me.\"",
                ),
            ],
        );
        let clips = find_clips(&order);
        let names: Vec<&str> = clips.keys().map(String::as_str).collect();
        assert_eq!(names, ["dark elf/f", "dark elf/m", "twin_a", "vivec_god", "yagrum"]);
        assert_eq!(
            clips["dark elf/m"],
            [Clip { rank: 0, sound: "vo/d/m/hlo_dm001.mp3".into(), text: "Hello there, outlander.".into() }]
        );
        assert_eq!(clips["yagrum"][0].sound, "vo/misc/yagrum_1.mp3");
        assert_eq!(clips["twin_a"][0].text, "We are two of us.");
    }

    #[rstest]
    fn the_greetings_come_first_and_cries_and_mumbling_are_not_used(dir: TempDir) {
        let line = |id: &str| {
            info(id, "Some words for the clip.", 0, &[(b"RNAM", "Nord"), (b"SNAM", &format!("Vo\\n\\m\\{id}.mp3"))])
        };
        let order = load(
            dir.path(),
            &[
                dial("Attack", 1),
                line("atk"),
                dial("Hello", 1),
                line("hlo"),
                dial("Hit", 1),
                line("hit"),
                dial("Idle", 1),
                line("idl"),
                dial("Thief", 1),
                line("thf"),
                dial("A topic of a mod", 1),
                line("mod"),
            ],
        );
        let clips = find_clips(&order);
        let sounds: Vec<&str> = clips["nord/m"].iter().map(|c| c.sound.as_str()).collect();
        assert_eq!(sounds, ["vo/n/m/hlo.mp3", "vo/n/m/mod.mp3", "vo/n/m/thf.mp3", "vo/n/m/atk.mp3"]);
    }

    #[rstest]
    fn copies_of_a_character_share_the_clips(dir: TempDir) {
        let voiced = |id: &str, actor: &str| {
            info(id, "A line with some words.", -1, &[(b"ONAM", actor), (b"SNAM", &format!("Vo\\{id}.mp3"))])
        };
        let named = |actor: &str, name: &str, race: &str| {
            record(b"NPC_", &[(b"NAME", &z(actor)), (b"FNAM", &z(name)), (b"RNAM", &z(race)), (b"FLAG", &[1, 0, 0, 0])])
        };
        let order = load(
            dir.path(),
            &[
                named("svenja snow-song", "Svenja Snow-Song", "Nord"),
                named("svenja_outside", "Svenja Snow-Song ", "Nord"),
                named("svenja_ghost", "Svenja Snow-Song", "Breton"),
                named("other", "Other", "Nord"),
                dial("Hello", 1),
                voiced("1", "svenja_outside"),
                voiced("2", "svenja snow-song"),
                voiced("3", "svenja_ghost"),
                voiced("4", "other"),
            ],
        );
        let mut clips = find_clips(&order);
        let aliases = merge_copies(&order, &mut clips);
        assert_eq!(aliases, BTreeMap::from([("svenja_outside".to_string(), "svenja snow-song".to_string())]));
        let sounds: Vec<(&str, Vec<&str>)> =
            clips.iter().map(|(n, l)| (n.as_str(), l.iter().map(|c| c.sound.as_str()).collect())).collect();
        assert_eq!(
            sounds,
            [
                ("other", vec!["vo/4.mp3"]),
                ("svenja snow-song", vec!["vo/1.mp3", "vo/2.mp3"]),
                ("svenja_ghost", vec!["vo/3.mp3"]),
            ]
        );
    }

    #[rstest]
    #[case::race("dark elf/m", "dark-elf-m")]
    #[case::actor("Vivec_God", "vivec_god")]
    #[case::odd("a b/../c", "a-b----c")]
    fn file_names(#[case] name: &str, #[case] expected: &str) {
        assert_eq!(file_name(name), expected);
    }

    /// Data directories: a loose file in the second directory, and three in a BSA.
    fn sounds(dir: &Path) -> Sounds {
        let (a, b) = (dir.join("a"), dir.join("b"));
        touch(&b.join("Sound/Vo/D/M/one.mp3"), TONE);
        let archive = touch(
            &a.join("Morrowind.bsa"),
            &bsa_with(&[
                ("sound\\vo\\d\\m\\one.mp3", b"old"),
                ("sound\\vo\\d\\m\\two.mp3", TONE),
                ("sound\\vo\\d\\m\\three.mp3", TONE),
                ("sound\\vo\\d\\m\\junk.mp3", b"junk"),
            ]),
        );
        Sounds::new(&[a, b], &[archive])
    }

    #[rstest]
    fn loose_files_have_priority(dir: TempDir) {
        let sounds = sounds(dir.path());
        assert_eq!(sounds.read("vo/d/m/one.mp3").unwrap().unwrap(), TONE);
        assert_eq!(sounds.read("vo/d/m/two.mp3").unwrap().unwrap(), TONE);
        assert!(sounds.read("vo/d/m/none.mp3").is_none());
    }

    fn clip(file: &str, text: &str) -> Clip {
        Clip { rank: 0, sound: format!("vo/d/m/{file}.mp3"), text: text.into() }
    }

    #[rstest]
    #[case::given_order(&["vo/d/m/two.mp3", "vo/k/m/one.mp3"], Ok(vec!["Two.", "Khajiit one."]))]
    #[case::one_voice(&["vo/d/m/one.mp3"], Ok(vec!["One."]))]
    #[case::unknown(&["vo/d/m/one.mp3", "vo/d/m/x.mp3", "vo/k/m/y.mp3"], Err(vec!["vo/d/m/x.mp3", "vo/k/m/y.mp3"]))]
    fn pick_finds_the_files_in_the_given_order(
        #[case] files: &[&str],
        #[case] expected: std::result::Result<Vec<&str>, Vec<&str>>,
    ) {
        let clips = BTreeMap::from([
            ("dark elf/m".to_string(), vec![clip("one", "One."), clip("two", "Two.")]),
            (
                "khajiit/m".to_string(),
                vec![Clip { rank: 0, sound: "vo/k/m/one.mp3".into(), text: "Khajiit one.".into() }],
            ),
        ]);
        let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
        let result = pick(&clips, &files).map(|list| list.into_iter().map(|c| c.text).collect::<Vec<_>>());
        let expected = expected
            .map(|texts| texts.iter().map(|t| t.to_string()).collect())
            .map_err(|files| files.iter().map(|f| f.to_string()).collect());
        assert_eq!(result, expected);
    }

    #[rstest]
    fn build_joins_clips(dir: TempDir) {
        let sounds = sounds(dir.path());
        let clips = [
            clip("junk", "Not audio."),
            clip("none", "No file."),
            clip("one", "First."),
            clip("three", "Second."),
            clip("two", "Third."),
        ];
        let reference = build("dark elf/m", &clips, &sounds, 3.0).unwrap();
        assert_eq!(reference.text, "First. Second. Third.");
        assert!((3.0..4.0).contains(&reference.seconds), "{}", reference.seconds);
        assert_eq!(&reference.wav[..4], b"RIFF");
        assert_eq!(reference.file_name(), "dark-elf-m");
        // the same clips give the same hash; fewer clips give another hash
        assert_eq!(build("dark elf/m", &clips, &sounds, 3.0).unwrap().hash, reference.hash);
        let shorter = build("x", &clips, &sounds, 1.0);
        assert!(shorter.is_none(), "one second is less than the minimum");
    }

    #[rstest]
    fn build_needs_enough_audio(dir: TempDir) {
        let sounds = sounds(dir.path());
        assert!(build("x", &[clip("one", "Only one.")], &sounds, 10.0).is_none());
    }

    /// A `Cloner` that gives the voice "clone-<file name>" and records the references.
    #[derive(Default)]
    pub struct FakeCloner {
        pub references: Mutex<Vec<String>>,
        /// The words of each reference, by name.
        pub texts: Mutex<BTreeMap<String, String>>,
    }

    impl Cloner for FakeCloner {
        fn speaker(&self, _: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker> {
            self.references.lock().unwrap().push(reference.name.clone());
            self.texts.lock().unwrap().insert(reference.name.clone(), reference.text.clone());
            // the first server gives the names of the tests; each other server has voices of its own
            let first = server.name == "tts";
            let prefix = if first { String::new() } else { format!("{}:", server.name) };
            Ok(Speaker::named(&format!("{prefix}clone-{}", reference.file_name())))
        }
    }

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

    #[rstest]
    #[case::yes(Some("yes"), true)]
    #[case::upper(Some(" TRUE "), true)]
    #[case::one(Some("1"), true)]
    #[case::no(Some("no"), false)]
    #[case::empty(Some(""), false)]
    #[case::unset(None, false)]
    fn consent(#[case] value: Option<&str>, #[case] expected: bool) {
        assert_eq!(consent_given(value), expected);
    }
}
