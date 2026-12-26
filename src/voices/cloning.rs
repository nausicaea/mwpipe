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
use std::path::PathBuf;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::util::{Context, Result, game_path, hex, resolve_ci};
use crate::{bail, bsa};

use super::audio::{self, Pcm, RATE};
use super::config::{REFERENCE_SECONDS, Server, VoiceConfig};
use super::norm;
use super::records::{Kind, LoadOrder, Sex};
use super::speed;

mod http;

pub use http::HttpCloner;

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
/// The silence at the end of each reference, in seconds. Many clips of the game stop in the sound of the last word. Without
/// silence, OmniVoice makes a short muttering at the start of each generated part (ADR-0025).
const END_SECONDS: f32 = 0.3;
/// The part of `END_SECONDS` that audio.cpp keeps (ADR-0025).
const KEPT_SECONDS: f32 = 0.2;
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

/// The name of the reference for a race and sex: "race/sex". The name for one actor is the actor ID.
pub fn group_name(race: &str, sex: &str) -> String {
    format!("{race}/{sex}")
}

/// Return true if the reference name is a race and sex, not an actor ID.
pub fn is_group(name: &str) -> bool {
    name.contains('/')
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

/// All usable `Say` lines of the scripts, also the lines that `find_clips` gives to no voice: `Player->Say` (the scripts
/// of Dagoth Ur play his voice in this way) and the scripts of no character. Only the user can know the speaker, thus
/// only `pick` uses them. A script can name a WAV file where the game has an MP3 file: the name of the clip is then the
/// MP3 file, as the game finds it.
pub fn script_clips(order: &LoadOrder) -> Vec<Clip> {
    let mut clips = Vec::new();
    for text in order.scripts.values() {
        for say in SAY.captures_iter(text) {
            let sound = game_path(say[3].trim());
            let sound = sound.strip_suffix(".wav").map(|stem| format!("{stem}.mp3")).unwrap_or(sound);
            clips.extend(usable(&sound, &say[4], SAY_RANK));
        }
    }
    sort_clips(&mut clips); // the scripts have no order
    clips
}

/// The clips of a hand-picked reference (`[cloning.references]`): the voiced lines with these sound files, in this
/// order. A file can be a line of any voice (`clips`, from `find_clips`) or of any script (`said`, from `script_clips`).
/// Return the files that are not a usable voiced line.
pub fn pick(
    clips: &BTreeMap<String, Vec<Clip>>,
    said: &[Clip],
    files: &[String],
) -> std::result::Result<Vec<Clip>, Vec<String>> {
    // a line of `clips` has priority
    let by_sound: HashMap<&str, &Clip> =
        said.iter().chain(clips.values().flatten()).map(|c| (c.sound.as_str(), c)).collect();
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
    /// 16-bit PCM mono WAV, 24 kHz, with `END_SECONDS` of silence at the end.
    pub wav: Vec<u8>,
    /// The words of the clip.
    pub text: String,
    /// The length of the clip without the silence at the end.
    pub seconds: f32,
    /// The SHA-256 of the clip and its words. The cache keys of the lines use it.
    pub hash: String,
}

impl Reference {
    /// The frames of audio for each letter, as audio.cpp calculates them from the clip.
    pub fn frames_per_letter(&self) -> Option<f64> {
        speed::frames_per_letter(self.seconds + KEPT_SECONDS, &self.text)
    }

    /// A reference from 24 kHz mono samples and their words. This function adds the silence at the end.
    fn new(name: &str, samples: Vec<f32>, text: String) -> Reference {
        let mut pcm = Pcm { rate: RATE, samples };
        let seconds = pcm.seconds();
        pcm.samples.extend(silence(END_SECONDS));
        let wav = audio::wav(&pcm);
        let mut digest = Sha256::new();
        digest.update(&wav);
        digest.update([0]);
        digest.update(text.as_bytes());
        Reference { name: name.to_string(), wav, text, seconds, hash: hex(&digest.finalize()) }
    }

    /// The name for files and server profiles.
    pub fn file_name(&self) -> String {
        file_name(&self.name)
    }
}

/// Samples of silence at `RATE`.
fn silence(seconds: f32) -> impl Iterator<Item = f32> {
    std::iter::repeat_n(0.0, (seconds * RATE as f32) as usize)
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
            samples.extend(silence(GAP_SECONDS));
        }
        samples.extend(pcm.samples);
        texts.push(clip.text.as_str());
        total = samples.len() as f32 / RATE as f32;
    }
    if total < MIN_SECONDS {
        return None;
    }
    Some(Reference::new(name, samples, texts.join(" ")))
}

/// A designed reference: a WAV clip that the user made (for example with scripts/voice-designer.html) and its
/// transcript. Stop if the clip is not from `MIN_SECONDS` to `REFERENCE_SECONDS.end()` long, or has no words.
pub fn designed(name: &str, wav: &[u8], transcript: &str) -> Result<Reference> {
    let text = norm(transcript);
    if text.is_empty() {
        bail!("the transcript is empty");
    }
    let pcm = audio::resample(&audio::decode_wav(wav)?, RATE);
    let max = *REFERENCE_SECONDS.end();
    if !(MIN_SECONDS..=max).contains(&pcm.seconds()) {
        bail!("the clip has {:.1} s, but it must have {MIN_SECONDS} to {max} s", pcm.seconds());
    }
    Ok(Reference::new(name, pcm.samples, text))
}

/// The voice of the speech requests for one reference: the `voice` value and more JSON fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Speaker {
    pub voice: String,
    pub fields: Map<String, Value>,
    /// The frames of audio for each letter of the clip, for `speed::correction`. Only for audio.cpp with the clip in the
    /// request.
    pub frames_per_letter: Option<f64>,
}

impl Speaker {
    pub fn named(voice: &str) -> Speaker {
        Speaker { voice: voice.to_string(), ..Speaker::default() }
    }
}

/// Gives references to the TTS service. Tests replace it.
pub trait Cloner {
    /// The speaker of a reference on one server.
    fn speaker(&self, cfg: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker>;

    /// Start a new group of voices (`max_profiles` in `[cloning]`): the speakers of the earlier groups are not
    /// used now. The cloner can remove them when the server has no room for a new one.
    fn new_group(&self) {}
}

/// Return true if the value of `VOICE_CLONING_CONSENT` gives the consent.
pub fn consent_given(value: Option<&str>) -> bool {
    value.is_some_and(crate::util::is_yes)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bsa::tests::bsa_with;
    use crate::testutil::record;
    use crate::testutil::{dir, touch};
    use crate::voices::audio::tests::TONE;
    use crate::voices::records::read_load_order;
    use crate::voices::records::tests::{dial, info, npc, plugin, script, z};
    use rstest::rstest;
    use std::path::Path;
    use std::sync::Mutex;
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

    /// The lines of a script for the player or without a character are only for `pick`.
    #[rstest]
    fn script_clips_have_the_lines_without_a_known_speaker(dir: TempDir) {
        let order = load(
            dir.path(),
            &[
                npc("dagoth", "Dark Elf", false, "", ""),
                script(
                    "Welcome",
                    "begin Welcome\r\n\tPlayer->Say, \"Vo\\Misc\\Welcome B.wav\", \"Welcome to this place.\"\r\nend",
                ),
                script("Taunt", "begin Taunt\nPlayer->Say  \"vo\\misc\\Taunt 1.mp3\" \"Come to me, friend.\"\nend"),
                script("Short", "begin Short\nPlayer->Say \"vo\\misc\\hm.mp3\" \"Hmm.\"\nend"),
            ],
        );
        assert!(find_clips(&order).is_empty());
        let clips = script_clips(&order);
        let found: Vec<_> = clips.iter().map(|c| (c.sound.as_str(), c.text.as_str())).collect();
        let expected =
            [("vo/misc/taunt 1.mp3", "Come to me, friend."), ("vo/misc/welcome b.mp3", "Welcome to this place.")];
        assert_eq!(found, expected);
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
    #[case::script(&["vo/d/m/said.mp3", "vo/d/m/one.mp3"], Ok(vec!["Said.", "One."]))]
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
        let result = pick(&clips, &[clip("one", "Not this."), clip("said", "Said.")], &files)
            .map(|list| list.into_iter().map(|c| c.text).collect::<Vec<_>>());
        let expected = expected
            .map(|texts| texts.iter().map(|t| t.to_string()).collect())
            .map_err(|files| files.iter().map(|f| f.to_string()).collect());
        assert_eq!(result, expected);
    }

    /// The WAV file has the clip and then `END_SECONDS` of silence. `seconds` is the length of the clip only.
    fn assert_silent_end(reference: &Reference) {
        let pcm = audio::decode_wav(&reference.wav).unwrap();
        assert!((pcm.seconds() - reference.seconds - END_SECONDS).abs() < 0.001, "{}", pcm.seconds());
        let (clip, end) = pcm.samples.split_at(pcm.samples.len() - (END_SECONDS * RATE as f32) as usize);
        assert!(end.iter().all(|s| *s == 0.0));
        assert!(audio::peak(&clip[clip.len() - 2400..]) > 0.01, "the clip has sound until its end");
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
        assert_silent_end(&reference);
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

    /// A WAV clip of `seconds` seconds at 44.1 kHz.
    pub fn designed_wav(seconds: f32) -> Vec<u8> {
        audio::wav(&crate::testutil::tone(44_100, seconds, 0.3))
    }

    #[rstest]
    #[case::good(5.0, "  Well met,\n stranger. ", Ok("Well met, stranger."))]
    #[case::too_short(2.0, "Well met.", Err("the clip has 2.0 s, but it must have 3 to 60 s"))]
    #[case::too_long(61.0, "Well met.", Err("the clip has 61.0 s, but it must have 3 to 60 s"))]
    #[case::no_words(5.0, " \n", Err("the transcript is empty"))]
    fn designed_references(
        #[case] seconds: f32,
        #[case] transcript: &str,
        #[case] expected: std::result::Result<&str, &str>,
    ) {
        let result = designed("t_val_imga/m", &designed_wav(seconds), transcript);
        match expected {
            Ok(text) => {
                let reference = result.unwrap();
                assert_eq!((reference.name.as_str(), reference.text.as_str()), ("t_val_imga/m", text));
                assert!((reference.seconds - seconds).abs() < 0.01, "{}", reference.seconds);
                assert_eq!(u32::from_le_bytes(reference.wav[24..28].try_into().unwrap()), RATE);
                assert_silent_end(&reference);
            }
            Err(message) => assert_eq!(result.unwrap_err().to_string(), message),
        }
    }

    /// A `Cloner` that gives the voice "clone-<file name>" and records the references.
    #[derive(Default)]
    pub struct FakeCloner {
        pub references: Mutex<Vec<String>>,
        /// The words of each reference, by name.
        pub texts: Mutex<BTreeMap<String, String>>,
        /// The references of each group (`new_group`).
        pub groups: Mutex<Vec<Vec<String>>>,
    }

    impl Cloner for FakeCloner {
        fn speaker(&self, _: &VoiceConfig, server: &Server, reference: &Reference) -> Result<Speaker> {
            self.references.lock().unwrap().push(reference.name.clone());
            self.texts.lock().unwrap().insert(reference.name.clone(), reference.text.clone());
            if let Some(group) = self.groups.lock().unwrap().last_mut() {
                group.push(reference.name.clone());
            }
            // the first server gives the names of the tests; each other server has voices of its own
            let first = server.name == "tts";
            let prefix = if first { String::new() } else { format!("{}:", server.name) };
            Ok(Speaker::named(&format!("{prefix}clone-{}", reference.file_name())))
        }

        fn new_group(&self) {
            self.groups.lock().unwrap().push(Vec::new());
        }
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
