//! The settings of the voices step: `voices.toml` in the configuration directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::bail;
use crate::util::{Context, Result};

use super::english::DEFAULT_MACROS;
use super::norm;
use super::pronunciation::Pronunciation;
use super::target::Target;

/// `[tts]`: the TTS service. `endpoint`, `name` and `concurrency` are the first server; `[[tts.servers]]` adds
/// more servers with the same model.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TtsConfig {
    /// The base URL of an OpenAI-compatible server, for example http://localai:8080/v1.
    pub endpoint: String,
    /// The name of the first server, for its key in the key file (default: the host of `endpoint`).
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_model")]
    pub model: String,
    /// The language of the lines for the TTS model, for example "en". `None`: the requests have no language, and the
    /// model finds it from the text. After `parse`: without white space at the ends, and never empty.
    #[serde(default)]
    pub language: Option<String>,
    /// The number of requests at the same time. LocalAI makes the requests for one model one after the other,
    /// thus more than 1 does not make the step faster there.
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    /// The number of lines in one request (`Server::batch`).
    #[serde(default = "default_batch")]
    pub batch: usize,
    /// Seconds for one line.
    #[serde(default = "default_timeout")]
    pub timeout: u64,
    /// More JSON fields of each speech request, for example the seed. In each text, also in a table or a list,
    /// `RANDOM_SEED` is a new random number for each request.
    #[serde(default)]
    pub fields: BTreeMap<String, serde_json::Value>,
    /// `[[tts.servers]]`: the other servers.
    #[serde(default, rename = "servers")]
    more: Vec<ServerEntry>,
    /// After `parse`: all servers, the server of `endpoint` first.
    #[serde(skip)]
    pub servers: Vec<Server>,
}

/// The placeholder for a random number in `[tts.fields]`.
pub const RANDOM_SEED: &str = "{random_seed}";
/// The fields of the speech request that `[tts.fields]` cannot set: mwpipe or another setting sets them.
const REQUEST_FIELDS: [&str; 5] = ["model", "voice", "input", "response_format", "language"];

/// The field of audio.cpp for the reference clip. Only the lines with this field can go into a batch.
pub const VOICE_REF: &str = "voice_ref";
/// The most lines in one request. `docker/tts/gate.py` has the same limit.
pub const MAX_BATCH: usize = 64;

/// An entry of `[[tts.servers]]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerEntry {
    endpoint: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default = "default_concurrency")]
    concurrency: usize,
    #[serde(default = "default_batch")]
    batch: usize,
}

/// One TTS server. The servers share the jobs: each worker takes the next job when it is free, thus a fast
/// server makes more lines than a slow one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The name in the log and in the key file: `name`, or the host of the endpoint.
    pub name: String,
    /// The base URL, without a slash at the end.
    pub endpoint: String,
    /// The number of requests at the same time on this server.
    pub concurrency: usize,
    /// The number of lines in one request (`POST <endpoint>/tasks/batch` of audio.cpp). 1: one line in each request.
    pub batch: usize,
}

/// Check an endpoint and make the server. `table` names the entry in an error message.
fn server(endpoint: &str, name: Option<&str>, (concurrency, batch): (usize, usize), table: &str) -> Result<Server> {
    let endpoint = endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        bail!("set endpoint in {table}, for example http://localai:8080/v1");
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        bail!("endpoint in {table} must start with http:// or https://");
    }
    let host = crate::util::UrlParts::split(endpoint).hostname();
    let name = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&host).to_string();
    if name.is_empty() || name.contains(['=', '#']) || name.chars().any(char::is_whitespace) {
        bail!("the name of the server in {table} must not be empty or have '=', '#' or spaces");
    }
    if !(1..=MAX_BATCH).contains(&batch) {
        bail!("batch in {table} must be from 1 to {MAX_BATCH}");
    }
    Ok(Server { name, endpoint: endpoint.to_string(), concurrency: concurrency.max(1), batch })
}

/// The voice value that clones the voice of the original game: from its voice files (see `crate::voices::cloning`).
pub const ORIGINAL: &str = "original";
/// The voice that makes no files: the step skips the lines of that race, sex, creature or character.
pub const SKIP: &str = "skip";

/// How mwpipe gives a reference clip to the TTS service.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    /// A LocalAI Voice Library profile (`POST /api/voice-profiles`).
    #[default]
    Localai,
    /// A WAV and a text file in a directory that the TTS service reads.
    Directory,
    /// The clip in each speech request, in JSON fields.
    Inline,
}

/// `[cloning]`: the voices that mwpipe clones from the voice files of the game (the voice "original").
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct CloningConfig {
    pub method: Method,
    /// The length of a reference clip in seconds. In blind tests with OmniVoice HQ, 12 s and 20 s of the same
    /// clips sounded the same, and 12 s made each line about a third faster. A test with 6 s and 13.5 s gave
    /// approximately 1.2 s less for each line with 6 s, with a small loss of quality (ADR-0017).
    pub reference_seconds: f32,
    /// Clone the voice of each character that has voice files of its own in the game.
    pub unique_actors: bool,
    /// `unique_actors`: a character with a shorter reference clip gets the voice of its race and sex, because a
    /// clone of a short clip is weak. 0 is no minimum; a value above `reference_seconds` is `reference_seconds`.
    /// An entry "original" in `[actors]` has no minimum.
    pub unique_min_seconds: f32,
    /// `directory`: the directory for the clips, as mwpipe sees it.
    pub directory: Option<PathBuf>,
    /// `directory` and `inline`: the voice of the speech request. `{name}` is the name of the reference.
    pub voice: String,
    /// `inline`: JSON fields of the speech request. In each text, also in a table or a list, `{audio_base64}` is the
    /// WAV clip, `{text}` its words and `{name}` the name of the reference.
    pub fields: BTreeMap<String, serde_json::Value>,
    /// Hand-picked clips: reference name ("race/sex" or an actor ID) -> sound files of voiced lines of the game,
    /// relative to `Sound`. The reference is these files in this order; `reference_seconds` does not apply.
    /// After `parse`: the names in lower case, the files as `game_path` without "sound/".
    pub references: BTreeMap<String, Vec<String>>,
    /// Designed voices: a folder with `<name>.wav` and `<name>.txt` (the transcript) for each reference name
    /// ("race/sex" or an actor ID, as `cloning::file_name`). A designed voice replaces the clips of the game.
    pub designed_dir: Option<PathBuf>,
    /// `localai`: the most voice profiles that mwpipe keeps on a server at one time. With more cloned voices, the
    /// step makes the lines in groups of this many voices. LocalAI gives a user who is not an administrator at
    /// most 20 profiles. 0 is no limit.
    pub max_profiles: usize,
}

impl CloningConfig {
    /// The most cloned voices that the step makes at one time: `max_profiles`, for `localai` only.
    pub fn group_size(&self) -> usize {
        match (self.method, self.max_profiles) {
            (Method::Localai, n) if n > 0 => n,
            _ => usize::MAX,
        }
    }
}

/// A sound file of `[cloning.references]` as the clips name it: relative to `Sound`, `game_path` form.
fn sound_path(file: &str) -> String {
    let path = crate::util::game_path(file.trim()).trim_start_matches('/').to_string();
    path.strip_prefix("sound/").map(str::to_string).unwrap_or(path)
}

/// The limits of `reference_seconds`.
pub const REFERENCE_SECONDS: std::ops::RangeInclusive<f32> = 3.0..=60.0;

/// `skip_macros` in `[lines]`: `true` skips all lines with text macros. A list (for example `["%Name"]`) skips
/// only the texts where a listed macro has no value: mwpipe cannot fill it from the speaker or from `[macros]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum SkipMacros {
    All(bool),
    Listed(Vec<String>),
}

impl Default for SkipMacros {
    fn default() -> Self {
        SkipMacros::All(false)
    }
}

impl SkipMacros {
    /// Return true if the step skips all lines with macros.
    pub fn all(&self) -> bool {
        matches!(self, SkipMacros::All(true))
    }

    /// Return true if the step skips a text where the macro (lower case, without `%`) has no value.
    pub fn listed(&self, key: &str) -> bool {
        match self {
            SkipMacros::Listed(list) => list.iter().any(|m| m.trim_start_matches('%').eq_ignore_ascii_case(key)),
            SkipMacros::All(_) => false,
        }
    }
}

/// `[lines]`: the lines to generate.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct LineConfig {
    pub regenerate_changed: bool,
    /// Make only greetings. VoV's greetings-only mode needs no more, and a TTS model makes them in a much
    /// shorter time than all lines.
    pub greetings_only: bool,
    pub skip_macros: SkipMacros,
    /// Make a file for each rank of the player for the lines with %PCRank or %NextPCRank (VoV rows 1 and 4).
    /// Off by default: these files are many (about a fifth of all files), and each one takes TTS time.
    pub player_ranks: bool,
    /// The most texts that one run makes (0: no limit), for a test run.
    pub limit: usize,
    /// Make only the lines whose source (the plugin that adds the line first) is in this list. Empty: all
    /// sources. The names are in lower case after `parse`.
    pub plugins: Vec<String>,
}

/// The contents of voices.toml. The keys of the tables are in lower case after `load`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VoiceConfig {
    pub tts: TtsConfig,
    #[serde(default)]
    pub lines: LineConfig,
    /// "race/sex", "creature" and "default" -> voice name.
    #[serde(default)]
    pub voices: BTreeMap<String, String>,
    /// Actor ID -> voice name.
    #[serde(default)]
    pub actors: BTreeMap<String, String>,
    /// The full text of a line, as the plugin gives it -> the text to speak ("": no file). The step replaces the text
    /// before all other rules. The white space of the texts is as `norm` gives it after `parse`.
    #[serde(default)]
    pub overrides: BTreeMap<String, String>,
    /// Macro name without "%" -> replacement. "pcname," is the name of the player next to a comma.
    #[serde(default)]
    pub macros: BTreeMap<String, String>,
    /// The spellings for all speakers and for each speaker.
    #[serde(default)]
    pub pronunciation: Pronunciation,
    #[serde(default)]
    pub cloning: CloningConfig,
}

fn default_model() -> String {
    "omnivoice-cpp-hq".into()
}
fn default_concurrency() -> usize {
    1
}
fn default_batch() -> usize {
    1
}
fn default_timeout() -> u64 {
    300
}

impl Default for CloningConfig {
    fn default() -> Self {
        CloningConfig {
            method: Method::default(),
            reference_seconds: 6.0,
            unique_actors: true,
            unique_min_seconds: 6.0,
            directory: None,
            voice: "{name}".into(),
            fields: BTreeMap::new(),
            references: BTreeMap::new(),
            designed_dir: None,
            max_profiles: 20,
        }
    }
}

impl Default for LineConfig {
    fn default() -> Self {
        LineConfig {
            regenerate_changed: true,
            greetings_only: true,
            skip_macros: SkipMacros::All(false),
            player_ranks: false,
            limit: 0,
            plugins: Vec::new(),
        }
    }
}

impl VoiceConfig {
    pub fn load(path: &Path) -> Result<VoiceConfig> {
        if !path.is_file() {
            bail!(
                "The voices step needs {}. Copy config/voices.toml of mwpipe, and set the endpoint of your TTS service \
                 and its voices.",
                path.display()
            );
        }
        Self::parse(&fs::read_to_string(path).ctx(path)?)
            .map_err(|err| crate::util::Error::new(format!("{}: {err}", path.display())))
    }

    pub fn parse(text: &str) -> Result<VoiceConfig> {
        let mut cfg: VoiceConfig = match toml::from_str(text) {
            Ok(cfg) => cfg,
            Err(err) => bail!("{}", err.message()),
        };
        let tts = &mut cfg.tts;
        let first = server(&tts.endpoint, tts.name.as_deref(), (tts.concurrency, tts.batch), "[tts]")?;
        tts.endpoint = first.endpoint.clone();
        tts.concurrency = first.concurrency;
        tts.servers = vec![first];
        tts.language = tts.language.take().map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
        for (i, entry) in tts.more.iter().enumerate() {
            let table = format!("[[tts.servers]] number {}", i + 1);
            let added = server(&entry.endpoint, entry.name.as_deref(), (entry.concurrency, entry.batch), &table)?;
            if let Some(same) = tts.servers.iter().find(|s| s.name == added.name || s.endpoint == added.endpoint) {
                bail!(
                    "two TTS servers have the name {} or the endpoint {}. Give each server its own name and \
                     endpoint",
                    same.name,
                    same.endpoint
                );
            }
            tts.servers.push(added);
        }
        let lower = |map: &BTreeMap<String, String>| -> BTreeMap<String, String> {
            map.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect()
        };
        cfg.voices = lower(&cfg.voices);
        cfg.lines.plugins = cfg.lines.plugins.iter().map(|p| p.trim().to_lowercase()).collect();
        if cfg.lines.plugins.iter().any(String::is_empty) {
            bail!(
                "plugins in [lines] has an empty name. Give the file name of each plugin, for example \"Morrowind.esm\""
            );
        }
        cfg.actors = lower(&cfg.actors);
        let mut overrides = BTreeMap::new();
        for (text, spoken) in &cfg.overrides {
            let key = norm(text);
            if key.is_empty() {
                bail!("[overrides] has an empty text. Give the full text of a line");
            }
            if overrides.insert(key, norm(spoken)).is_some() {
                bail!("[overrides] has the text {text:?} two times (a line break is the same as a space)");
            }
        }
        cfg.overrides = overrides;
        let mine: BTreeMap<String, String> =
            cfg.macros.iter().map(|(k, v)| (k.trim_start_matches('%').to_lowercase(), v.clone())).collect();
        cfg.macros = DEFAULT_MACROS.iter().map(|(k, v)| (k.to_string(), v.to_string())).chain(mine).collect();
        let cloning = &cfg.cloning;
        if !REFERENCE_SECONDS.contains(&cloning.reference_seconds) {
            bail!(
                "reference_seconds in [cloning] must be from {} to {}",
                REFERENCE_SECONDS.start(),
                REFERENCE_SECONDS.end()
            );
        }
        if !(0.0..=*REFERENCE_SECONDS.end()).contains(&cloning.unique_min_seconds) {
            bail!("unique_min_seconds in [cloning] must be from 0 to {}", REFERENCE_SECONDS.end());
        }
        for (name, files) in &cloning.references {
            if files.is_empty() {
                bail!("\"{name}\" in [cloning.references] needs one or more sound files");
            }
        }
        if cloning.method == Method::Directory && cloning.directory.is_none() {
            bail!("method = \"directory\" in [cloning] needs directory, for example \"/references\"");
        }
        if cloning.method == Method::Inline && cloning.fields.is_empty() {
            bail!(
                "method = \"inline\" in [cloning] needs [cloning.fields], for example ref_audio = \"{{audio_base64}}\""
            );
        }
        let has_clip = cloning.method == Method::Inline && cloning.fields.contains_key(VOICE_REF);
        if let Some(server) = cfg.tts.servers.iter().find(|s| s.batch > 1).filter(|_| !has_clip) {
            bail!(
                "batch = {} for the TTS server {} needs audio.cpp, with method = \"inline\" in [cloning] and {VOICE_REF} in \
                 [cloning.fields]. Set batch = 1 for a different server",
                server.batch,
                server.name
            );
        }
        for field in cfg.tts.fields.keys() {
            if REQUEST_FIELDS.contains(&field.as_str()) {
                bail!(
                    "[tts.fields] must not have {field}: mwpipe sets this field of the request (see [tts] and [voices])"
                );
            }
            if cloning.method == Method::Inline && cloning.fields.contains_key(field) {
                bail!("[tts.fields] and [cloning.fields] both have {field}. Set it only in one of them");
            }
        }
        cfg.cloning.references = std::mem::take(&mut cfg.cloning.references)
            .into_iter()
            .map(|(name, files)| (name.to_lowercase(), files.iter().map(|f| sound_path(f)).collect()))
            .collect();
        Ok(cfg)
    }

    /// Return true if a voice in this file is `original`, or mwpipe clones the voices of unique characters.
    pub fn uses_cloning(&self) -> bool {
        self.cloning.unique_actors || self.voices.values().chain(self.actors.values()).any(|v| v == ORIGINAL)
    }

    /// The text to speak in place of the text of a line (`[overrides]`). An empty text makes no file.
    pub fn override_for(&self, text: &str) -> Option<&str> {
        if self.overrides.is_empty() {
            return None;
        }
        self.overrides.get(&norm(text)).map(String::as_str)
    }

    /// The voice of a target directory (the parts below Sound/Vo/AIV, without the file name): the actor, then
    /// "race/sex", then the race alone (both sexes), then `default`.
    pub fn voice_for(&self, dir: &[String]) -> Option<&String> {
        let target = Target::of(dir)?;
        let actor = target.actor().and_then(|actor| self.actors.get(actor));
        let group = || self.voices.get(&target.group());
        let default = || self.voices.get("default");
        match target {
            Target::Creature(None) => group().or_else(default),
            Target::Creature(Some(_)) => actor.or_else(group), // the default is not for one creature
            Target::Npc { race, .. } => actor.or_else(group).or_else(|| self.voices.get(race)).or_else(default),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn config() -> VoiceConfig {
        VoiceConfig::parse(
            "[tts]\nendpoint = \"http://x:8080/v1/\"\nmodel = \"kokoro\"\n\
             [voices]\ndefault = \"n\"\n\"Dark Elf/m\" = \"dm\"\ncreature = \"c\"\n\
             T_Val_Imga = \"skip\"\n\"t_val_imga/m\" = \"im\"\n[actors]\nFargoth = \"f\"\n[macros]\n\"%PCRace\" = \"stranger\"\n\"%PCName,\" = \"friend\"\n",
        )
        .unwrap()
    }

    #[test]
    fn parse_normalises_the_keys() {
        let cfg = config();
        assert_eq!((cfg.tts.endpoint.as_str(), cfg.tts.model.as_str()), ("http://x:8080/v1", "kokoro"));
        assert_eq!(cfg.tts.concurrency, 1);
        assert_eq!((cfg.macros["pcrace"].as_str(), cfg.macros["cell"].as_str()), ("stranger", "here"));
        assert_eq!((cfg.macros["pcname,"].as_str(), cfg.macros.get("pcname")), ("friend", None));
        assert!(cfg.lines.regenerate_changed);
    }

    #[rstest]
    #[case::names("[\"Morrowind.esm\", \" Cyr_Main.ESM \"]", Some(&["morrowind.esm", "cyr_main.esm"][..]))]
    #[case::none("[]", Some(&[][..]))]
    #[case::empty_name("[\"Morrowind.esm\", \" \"]", None)]
    fn plugins_are_lower_case_names(#[case] value: &str, #[case] expected: Option<&[&str]>) {
        let cfg = VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://x\"\n[lines]\nplugins = {value}\n"));
        assert_eq!(cfg.ok().map(|c| c.lines.plugins), expected.map(|e| e.iter().map(|p| p.to_string()).collect()));
    }

    #[rstest]
    #[case::not_set("", None)]
    #[case::empty("language = \" \"", None)]
    #[case::code("language = \" en \"", Some("en"))]
    #[case::name("language = \"English\"", Some("English"))]
    fn language(#[case] line: &str, #[case] expected: Option<&str>) {
        let cfg = VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://x\"\n{line}\n")).unwrap();
        assert_eq!(cfg.tts.language.as_deref(), expected);
    }

    #[test]
    fn defaults_make_a_short_first_run() {
        let cfg = VoiceConfig::parse("[tts]\nendpoint = \"http://x\"\n").unwrap();
        assert_eq!((cfg.tts.model.as_str(), cfg.tts.concurrency), ("omnivoice-cpp-hq", 1));
        assert!(cfg.lines.greetings_only && !cfg.lines.player_ranks);
        assert_eq!(cfg.lines, LineConfig::default());
    }

    #[rstest]
    #[case::game_form("Vo\\\\D\\\\m\\\\Hlo_DM043.mp3", "vo/d/m/hlo_dm043.mp3")]
    #[case::slashes("vo/d/m/hlo_dm043.mp3", "vo/d/m/hlo_dm043.mp3")]
    #[case::with_sound_dir("Sound/Vo/d/m/Hlo_DM043.mp3", "vo/d/m/hlo_dm043.mp3")]
    #[case::leading_slash(" /Sound/Vo/d/m/Hlo_DM043.mp3 ", "vo/d/m/hlo_dm043.mp3")]
    fn references_name_the_sound_files_as_the_clips(#[case] file: &str, #[case] expected: &str) {
        let text = format!("[tts]\nendpoint = \"http://x\"\n[cloning.references]\n\"Dark Elf/m\" = [\"{file}\"]\n");
        let cfg = VoiceConfig::parse(&text).unwrap();
        assert_eq!(cfg.cloning.references["dark elf/m"], [expected]);
    }

    #[rstest]
    #[case::race_and_sex(&["dark elf", "m"], Some("dm"))]
    #[case::default(&["nord", "f"], Some("n"))]
    #[case::actor(&["wood elf", "m", "fargoth"], Some("f"))]
    #[case::faction_dir(&["nord", "m", "hlaalu"], Some("n"))]
    #[case::creature(&["creature", "mudcrab"], Some("c"))]
    #[case::creature_actor(&["creature", "fargoth"], Some("f"))]
    #[case::fallback(&["creature"], Some("c"))]
    #[case::race_both_sexes(&["t_val_imga", "f"], Some("skip"))]
    #[case::race_and_sex_first(&["t_val_imga", "m"], Some("im"))]
    #[case::race_actor(&["t_val_imga", "m", "fargoth"], Some("f"))]
    fn voice_for(#[case] dir: &[&str], #[case] expected: Option<&str>) {
        let dir: Vec<String> = dir.iter().map(|s| s.to_string()).collect();
        assert_eq!(config().voice_for(&dir).map(String::as_str), expected);
    }

    #[test]
    fn without_creature_voice() {
        let cfg = VoiceConfig::parse("[tts]\nendpoint = \"http://x\"\n[voices]\ndefault = \"n\"\n").unwrap();
        assert_eq!(cfg.voice_for(&["creature".to_string()]).map(String::as_str), Some("n"));
        assert_eq!(cfg.voice_for(&["creature".to_string(), "mudcrab".to_string()]), None);
    }

    #[rstest]
    #[case::no_tts("[voices]\n")]
    #[case::empty_endpoint("[tts]\nendpoint = \"\"\n")]
    #[case::no_scheme("[tts]\nendpoint = \"localai:8080\"\n")]
    #[case::bad_toml("[tts\n")]
    #[case::empty_reference("[tts]\nendpoint = \"http://x\"\n[cloning.references]\n\"nord/m\" = []\n")]
    #[case::override_without_text("[tts]\nendpoint = \"http://x\"\n[overrides]\n\" \" = \"a\"\n")]
    #[case::same_override("[tts]\nendpoint = \"http://x\"\n[overrides]\n\"A b\" = \"a\"\n\"A  b\" = \"b\"\n")]
    #[case::pronunciation("[tts]\nendpoint = \"http://x\"\n[pronunciation.global]\nVivec = \"\"\n")]
    fn invalid(#[case] text: &str) {
        assert!(VoiceConfig::parse(text).is_err());
    }

    #[test]
    fn servers_follow_the_first_server() {
        let cfg = VoiceConfig::parse(
            "[tts]\nendpoint = \"http://host.docker.internal:8080/v1/\"\nconcurrency = 2\n\
             [[tts.servers]]\nendpoint = \"http://Federated.local:8080/v1\"\n\
             [[tts.servers]]\nendpoint = \"https://user@[::1]:9000/v1\"\nname = \"gpu\"\nconcurrency = 0\n",
        )
        .unwrap();
        let servers: Vec<(&str, &str, usize)> =
            cfg.tts.servers.iter().map(|s| (s.name.as_str(), s.endpoint.as_str(), s.concurrency)).collect();
        assert_eq!(
            servers,
            [
                ("host.docker.internal", "http://host.docker.internal:8080/v1", 2),
                ("federated.local", "http://Federated.local:8080/v1", 1),
                ("gpu", "https://user@[::1]:9000/v1", 1),
            ]
        );
        assert_eq!(cfg.tts.endpoint, "http://host.docker.internal:8080/v1");
    }

    #[rstest]
    #[case::same_name("[[tts.servers]]\nendpoint = \"http://x:9000/v1\"\n")]
    #[case::same_endpoint("[[tts.servers]]\nendpoint = \"http://x/v1\"\nname = \"other\"\n")]
    #[case::no_endpoint("[[tts.servers]]\nname = \"other\"\n")]
    #[case::no_scheme("[[tts.servers]]\nendpoint = \"y:8080\"\n")]
    #[case::unknown_key("[[tts.servers]]\nendpoint = \"http://y\"\nmodel = \"m\"\n")]
    #[case::name_with_equals("[[tts.servers]]\nendpoint = \"http://y\"\nname = \"a=b\"\n")]
    fn invalid_servers(#[case] servers: &str) {
        let text = format!("[tts]\nendpoint = \"http://x/v1\"\n{servers}");
        assert!(VoiceConfig::parse(&text).is_err(), "{text}");
    }

    const CLIP: &str = "[cloning]\nmethod = \"inline\"\n[cloning.fields]\nvoice_ref = \"{audio_base64}\"\n";

    #[test]
    fn each_server_has_its_batch() {
        let server = "[[tts.servers]]\nendpoint = \"http://y\"\n";
        let text = format!("[tts]\nendpoint = \"http://x\"\nbatch = 4\n{server}{CLIP}");
        let servers = VoiceConfig::parse(&text).unwrap().tts.servers;
        assert_eq!(servers.iter().map(|s| s.batch).collect::<Vec<_>>(), [4, 1]);
    }

    #[rstest]
    #[case::zero(0, CLIP, "batch in [tts] must be from 1 to 64")]
    #[case::too_large(65, CLIP, "batch in [tts] must be from 1 to 64")]
    #[case::profiles(2, "", "needs audio.cpp")]
    #[case::other_field(2, "[cloning]\nmethod = \"inline\"\n[cloning.fields]\nref_audio = \"x\"\n", "needs audio.cpp")]
    fn invalid_batches(#[case] batch: usize, #[case] cloning: &str, #[case] message: &str) {
        let text = format!("[tts]\nendpoint = \"http://x\"\nbatch = {batch}\n{cloning}");
        let err = VoiceConfig::parse(&text).unwrap_err().to_string();
        assert!(err.contains(message), "{err}");
    }

    #[test]
    fn cloning_defaults() {
        let cfg = config();
        assert_eq!(cfg.cloning, CloningConfig::default());
        assert_eq!((cfg.cloning.method, cfg.cloning.reference_seconds), (Method::Localai, 6.0));
        assert_eq!(cfg.cloning.unique_min_seconds, cfg.cloning.reference_seconds);
        assert!(cfg.uses_cloning());
    }

    #[rstest]
    #[case::not_set("", false, &[])]
    #[case::all("skip_macros = true", true, &[])]
    #[case::listed("skip_macros = [\"%Name\", \"rank\"]", false, &["name", "rank"])]
    fn skip_macros(#[case] lines: &str, #[case] all: bool, #[case] listed: &[&str]) {
        let skip = VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://tts\"\n[lines]\n{lines}\n"))
            .unwrap()
            .lines
            .skip_macros;
        assert_eq!(skip.all(), all);
        for key in ["name", "rank", "class"] {
            assert_eq!(skip.listed(key), listed.contains(&key), "{key}");
        }
    }

    #[rstest]
    #[case::seed("params = { seed = \"{random_seed}\" }", None)]
    #[case::field_of_mwpipe("voice = \"x\"", Some("must not have voice"))]
    #[case::language("language = \"en\"", Some("must not have language"))]
    #[case::field_of_the_clip("ref_text = \"x\"", Some("both have ref_text"))]
    fn tts_fields_must_not_replace_other_fields(#[case] fields: &str, #[case] expected: Option<&str>) {
        let text = format!(
            "[tts]\nendpoint = \"http://tts\"\n[tts.fields]\n{fields}\n\
             [cloning]\nmethod = \"inline\"\n[cloning.fields]\nref_text = \"{{text}}\"\n"
        );
        match (VoiceConfig::parse(&text), expected) {
            (Ok(cfg), None) => assert_eq!(cfg.tts.fields.len(), 1),
            (Err(err), Some(expected)) => assert!(err.to_string().contains(expected), "{err}"),
            (result, _) => panic!("{result:?}"),
        }
    }

    #[rstest]
    #[case::localai("method = \"localai\"", true)]
    #[case::directory("method = \"directory\"\ndirectory = \"/references\"", true)]
    #[case::directory_without_path("method = \"directory\"", false)]
    #[case::inline("method = \"inline\"\n[cloning.fields]\nref_audio = \"{audio_base64}\"", true)]
    #[case::inline_table(
        "method = \"inline\"\n[cloning.fields]\nvoice_ref = { type = \"base64\", data = \"{audio_base64}\" }",
        true
    )]
    #[case::inline_without_fields("method = \"inline\"", false)]
    #[case::unknown_method("method = \"magic\"", false)]
    #[case::short("reference_seconds = 2", false)]
    #[case::long("reference_seconds = 61", false)]
    #[case::three("reference_seconds = 3", true)]
    #[case::no_minimum("unique_min_seconds = 0", true)]
    #[case::negative_minimum("unique_min_seconds = -1", false)]
    #[case::minimum_too_long("unique_min_seconds = 61", false)]
    fn cloning_settings(#[case] cloning: &str, #[case] valid: bool) {
        let text = format!("[tts]\nendpoint = \"http://x\"\n[cloning]\n{cloning}\n");
        assert_eq!(VoiceConfig::parse(&text).is_ok(), valid, "{text}");
    }

    #[rstest]
    #[case::nothing("unique_actors = false", "", false)]
    #[case::race("unique_actors = false", "[voices]\n\"nord/m\" = \"original\"", true)]
    #[case::actor("unique_actors = false", "[actors]\nvivec_god = \"original\"", true)]
    #[case::unique("", "", true)]
    fn uses_cloning(#[case] cloning: &str, #[case] rest: &str, #[case] expected: bool) {
        let text = format!("[tts]\nendpoint = \"http://x\"\n[cloning]\n{cloning}\n{rest}\n");
        assert_eq!(VoiceConfig::parse(&text).unwrap().uses_cloning(), expected);
    }

    #[test]
    fn repository_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/voices.toml");
        assert!(!VoiceConfig::load(&path).unwrap().tts.endpoint.is_empty());
    }
}
