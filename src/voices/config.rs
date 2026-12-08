//! The settings of the voices step: `voices.toml` in the configuration directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::bail;
use crate::util::{Context, Result};

/// The replacements for the text macros of the dialogue. "" removes the macro. `%PCName` is always removed.
pub const DEFAULT_MACROS: &[(&str, &str)] = &[
    ("pcrace", "outlander"),
    ("pcclass", "traveler"),
    ("pcrank", "friend"),
    ("nextpcrank", "the next rank"),
    ("pccrimelevel", ""),
    ("name", ""),
    ("race", ""),
    ("class", ""),
    ("faction", ""),
    ("rank", ""),
    ("cell", "here"),
];

/// `[tts]`: the TTS service.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TtsConfig {
    /// The base URL of an OpenAI-compatible server, for example http://localai:8080/v1.
    pub endpoint: String,
    #[serde(default = "default_model")]
    pub model: String,
    /// The number of requests at the same time.
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    /// Seconds for one line.
    #[serde(default = "default_timeout")]
    pub timeout: u64,
}

/// `[output]`: the MP3 files.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct OutputConfig {
    #[serde(default = "default_bitrate")]
    pub bitrate: String,
}

/// `[lines]`: the lines to generate.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LineConfig {
    #[serde(default = "yes")]
    pub regenerate_changed: bool,
    #[serde(default)]
    pub greetings_only: bool,
    #[serde(default)]
    pub skip_macros: bool,
}

/// The contents of voices.toml. The keys of the tables are in lower case after `load`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct VoiceConfig {
    pub tts: TtsConfig,
    #[serde(default)]
    pub output: OutputConfig,
    #[serde(default)]
    pub lines: LineConfig,
    /// "race/sex", "creature" and "default" -> voice name.
    #[serde(default)]
    pub voices: BTreeMap<String, String>,
    /// Actor ID -> voice name.
    #[serde(default)]
    pub actors: BTreeMap<String, String>,
    /// Macro name without "%" -> replacement.
    #[serde(default)]
    pub macros: BTreeMap<String, String>,
}

fn default_model() -> String {
    "tts-1".into()
}
fn default_concurrency() -> usize {
    2
}
fn default_timeout() -> u64 {
    300
}
fn default_bitrate() -> String {
    "64k".into()
}
fn yes() -> bool {
    true
}

impl Default for OutputConfig {
    fn default() -> Self {
        OutputConfig { bitrate: default_bitrate() }
    }
}

impl Default for LineConfig {
    fn default() -> Self {
        LineConfig { regenerate_changed: true, greetings_only: false, skip_macros: false }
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
        if cfg.tts.endpoint.trim().is_empty() {
            bail!("set endpoint in [tts], for example http://localai:8080/v1");
        }
        if !cfg.tts.endpoint.starts_with("http://") && !cfg.tts.endpoint.starts_with("https://") {
            bail!("endpoint in [tts] must start with http:// or https://");
        }
        cfg.tts.endpoint = cfg.tts.endpoint.trim_end_matches('/').to_string();
        cfg.tts.concurrency = cfg.tts.concurrency.max(1);
        let lower = |map: &BTreeMap<String, String>| -> BTreeMap<String, String> {
            map.iter().map(|(k, v)| (k.to_lowercase(), v.clone())).collect()
        };
        cfg.voices = lower(&cfg.voices);
        cfg.actors = lower(&cfg.actors);
        let mine: BTreeMap<String, String> =
            cfg.macros.iter().map(|(k, v)| (k.trim_start_matches('%').to_lowercase(), v.clone())).collect();
        cfg.macros = DEFAULT_MACROS.iter().map(|(k, v)| (k.to_string(), v.to_string())).chain(mine).collect();
        Ok(cfg)
    }

    /// The voice of a target directory (the parts below Sound/Vo/AIV, without the file name).
    pub fn voice_for(&self, dir: &[String]) -> Option<&String> {
        match dir {
            [only] if only == "creature" => self.voices.get("creature").or_else(|| self.voices.get("default")),
            [first, actor, ..] if first == "creature" => self.actors.get(actor).or_else(|| self.voices.get("creature")),
            [race, sex, rest @ ..] => rest
                .first()
                .and_then(|actor| self.actors.get(actor))
                .or_else(|| self.voices.get(&format!("{race}/{sex}")))
                .or_else(|| self.voices.get("default")),
            _ => None,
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
             [actors]\nFargoth = \"f\"\n[macros]\n\"%PCRace\" = \"stranger\"\n",
        )
        .unwrap()
    }

    #[test]
    fn parse_normalises_the_keys() {
        let cfg = config();
        assert_eq!((cfg.tts.endpoint.as_str(), cfg.tts.model.as_str()), ("http://x:8080/v1", "kokoro"));
        assert_eq!((cfg.tts.concurrency, cfg.output.bitrate.as_str()), (2, "64k"));
        assert_eq!((cfg.macros["pcrace"].as_str(), cfg.macros["cell"].as_str()), ("stranger", "here"));
        assert!(cfg.lines.regenerate_changed);
    }

    #[rstest]
    #[case::race_and_sex(&["dark elf", "m"], Some("dm"))]
    #[case::default(&["nord", "f"], Some("n"))]
    #[case::actor(&["wood elf", "m", "fargoth"], Some("f"))]
    #[case::faction_dir(&["nord", "m", "hlaalu"], Some("n"))]
    #[case::creature(&["creature", "mudcrab"], Some("c"))]
    #[case::creature_actor(&["creature", "fargoth"], Some("f"))]
    #[case::fallback(&["creature"], Some("c"))]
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
    fn invalid(#[case] text: &str) {
        assert!(VoiceConfig::parse(text).is_err());
    }

    #[test]
    fn repository_example_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/voices.toml");
        assert!(!VoiceConfig::load(&path).unwrap().tts.endpoint.is_empty());
    }
}
