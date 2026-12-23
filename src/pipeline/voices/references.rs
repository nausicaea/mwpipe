//! The reference clips of the voice `original`: which characters get a voice of their own, and which clips
//! make each reference.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::bail;
use crate::util::{Context, Error, Result, ext_lower, file_name, file_stem, sorted_dir};
use crate::voices::cloning::{self, Clip, Reference, Sounds};
use crate::voices::config::{ORIGINAL, REFERENCE_SECONDS, VoiceConfig};
use crate::voices::records::{LoadOrder, Sex};
use crate::voices::{self, ClonedVoice};

/// The largest file of a designed voice that mwpipe reads. A WAV clip of 60 s (48 kHz, 32 bits, stereo) has 23 MB.
const MAX_DESIGNED_BYTES: u64 = 32 << 20;

/// The reference clips for the voice `original`, and the copies of characters.
#[derive(Default)]
pub(super) struct References {
    /// Reference name -> its clip.
    pub clips: BTreeMap<String, Reference>,
    /// Each copy of a character -> the first ID of that character (`cloning::merge_copies`).
    copies: BTreeMap<String, String>,
}

impl References {
    /// The voice of each reference name. A copy of a character has the voice of the first ID.
    pub fn cloned_voices(&self) -> voices::ClonedVoices {
        let voice = |name: &String, clip: &Reference| ClonedVoice { name: name.clone(), hash: clip.hash.clone() };
        let own = self.clips.iter().map(|(name, clip)| (name.clone(), voice(name, clip)));
        let copies = self
            .copies
            .iter()
            .filter_map(|(copy, first)| self.clips.get(first).map(|clip| (copy.clone(), voice(first, clip))));
        own.chain(copies).collect()
    }
}

/// Make the references. With `unique_actors`, each character with a reference of its
/// own gets the voice `original` in `[actors]` (if voices.toml does not set it). A reference in
/// `[cloning.references]` uses the hand-picked files.
pub(super) fn references(
    order: &LoadOrder,
    vcfg: &mut VoiceConfig,
    data_dirs: &[PathBuf],
    archives: &[PathBuf],
) -> Result<References> {
    if !vcfg.uses_cloning() {
        return Ok(References::default());
    }
    let mut found = BTreeMap::new();
    let sounds = Sounds::new(data_dirs, archives);
    let all = cloning::find_clips(order);
    let mut clips = all.clone();
    clips.retain(|name, _| cloning::is_group(name) || order.in_world(name));
    let copies = cloning::merge_copies(order, &mut clips);
    if !copies.is_empty() {
        log::info!("voices: {} actor IDs are copies of other characters and share their voices", copies.len());
        for (copy, first) in &copies {
            log::debug!("voices: {copy} has the voice of {first}");
        }
    }
    let picked = picked_clips(order, vcfg, &all, &copies)?;
    for name in picked.keys() {
        clips.entry(name.clone()).or_default();
    }
    let designed = match &vcfg.cloning.designed_dir {
        Some(dir) => designed_references(order, dir, &copies)?,
        None => BTreeMap::new(),
    };
    if let Some(name) = designed.keys().find(|n| picked.contains_key(*n)) {
        bail!(
            "\"{name}\" has a designed voice in designed_dir and hand-picked files in [cloning.references]. \
             Remove one of them"
        );
    }
    let rules = ReferenceRules::new(vcfg, &picked, &copies);
    let mut short = 0;
    for (name, clips) in &clips {
        if designed.contains_key(name) {
            continue;
        }
        let Some(want) = rules.wants(name, clips) else { continue };
        match rules.accept(name, &want, cloning::build(name, want.clips, &sounds, want.seconds))? {
            Outcome::Use(reference) => {
                found.insert(name.clone(), reference);
            }
            Outcome::TooShort => short += 1,
            Outcome::NotEnoughAudio => {}
        }
    }
    let min_unique = rules.min_unique;
    let from_game = found.len();
    if !designed.is_empty() {
        log::info!("voices: {} designed voices", designed.len());
    }
    found.extend(designed);
    let unique = if vcfg.cloning.unique_actors { add_unique_actors(vcfg, &found, &copies) } else { 0 };
    log::info!("voices: {from_game} voices cloned from the voice files of the game ({unique} unique characters)");
    if short > 0 {
        log::info!(
            "voices: {short} characters have less than {min_unique} s of usable voice files (unique_min_seconds), \
             thus they get the voice of their race and sex"
        );
    }
    Ok(References { clips: found, copies })
}

/// The rules that select the references: the settings of voices.toml, the hand-picked clips and the copies of
/// characters.
struct ReferenceRules<'a> {
    vcfg: &'a VoiceConfig,
    /// The clips of `[cloning.references]` by reference name.
    picked: &'a BTreeMap<String, Vec<Clip>>,
    /// Each copy of a character -> the first ID of that character.
    copies: &'a BTreeMap<String, String>,
    /// A voice in `[voices]` is `original`: the races and sexes get references.
    groups: bool,
    /// A character with fewer seconds of clips gets the voice of its race and sex (`unique_min_seconds`).
    min_unique: f32,
}

/// The reference that a name wants: the clips and the length of the reference.
#[derive(Debug, PartialEq)]
struct Want<'c> {
    clips: &'c [Clip],
    seconds: f32,
    /// The clips are from `[cloning.references]`.
    hand_picked: bool,
    /// A character that must get its own voice: it is hand-picked, or voices.toml sets it to `original`.
    explicit: bool,
}

/// What to do with a reference that `cloning::build` made.
#[derive(Debug, PartialEq)]
enum Outcome {
    Use(Reference),
    /// A character with too few seconds of clips. It gets the voice of its race and sex.
    TooShort,
    /// The game has too few usable clips for this name.
    NotEnoughAudio,
}

impl<'a> ReferenceRules<'a> {
    fn new(
        vcfg: &'a VoiceConfig,
        picked: &'a BTreeMap<String, Vec<Clip>>,
        copies: &'a BTreeMap<String, String>,
    ) -> Self {
        ReferenceRules {
            vcfg,
            picked,
            copies,
            groups: vcfg.voices.values().any(|v| v == ORIGINAL),
            min_unique: vcfg.cloning.unique_min_seconds.min(vcfg.cloning.reference_seconds),
        }
    }

    /// Return true if voices.toml sets the actor to `original`.
    fn is_original(&self, actor: &str) -> bool {
        self.vcfg.actors.get(actor).is_some_and(|v| v == ORIGINAL)
    }

    /// The reference that `name` (a race and sex, or an actor) wants, from the clips of the game or from the
    /// hand-picked clips. None if it wants no reference.
    fn wants<'c>(&self, name: &str, clips: &'c [Clip]) -> Option<Want<'c>>
    where
        'a: 'c,
    {
        let is_group = cloning::is_group(name);
        let hand = self.picked.get(name);
        let explicit = !is_group
            && (hand.is_some()
                || self.is_original(name)
                || self.copies.iter().any(|(copy, first)| first == name && self.is_original(copy)));
        let wanted = if is_group { self.groups } else { self.vcfg.cloning.unique_actors || explicit };
        if !wanted {
            return None;
        }
        Some(match hand {
            Some(list) => Want { clips: list, seconds: *REFERENCE_SECONDS.end(), hand_picked: true, explicit },
            None => Want { clips, seconds: self.vcfg.cloning.reference_seconds, hand_picked: false, explicit },
        })
    }

    /// Decide what to do with the reference that `cloning::build` made for `name`. Stop if the hand-picked
    /// clips give too little audio.
    fn accept(&self, name: &str, want: &Want, built: Option<Reference>) -> Result<Outcome> {
        let is_group = cloning::is_group(name);
        Ok(match built {
            Some(reference) if want.hand_picked => {
                let texts: Vec<&str> = want.clips.iter().map(|c| c.text.as_str()).collect();
                if reference.text != texts.join(" ") {
                    log::warn!(
                        "voices: reference {name}: mwpipe cannot use some hand-picked files (missing, cannot be \
                         decoded, shorter than 0.8 s, or more than 60 s in total). Run with --verbose for the details."
                    );
                }
                log::info!("voices: reference {name}: {:.1} s of hand-picked files", reference.seconds);
                Outcome::Use(reference)
            }
            None if want.hand_picked => {
                bail!(
                    "The hand-picked files of \"{name}\" in [cloning.references] give less than {} s of usable audio",
                    cloning::MIN_SECONDS
                )
            }
            Some(reference) if !is_group && !want.explicit && reference.seconds < self.min_unique => {
                log::debug!("voices: reference {name}: only {:.1} s, thus the voice of its race", reference.seconds);
                Outcome::TooShort
            }
            Some(reference) => {
                log::debug!("voices: reference {name}: {:.1} s: {}", reference.seconds, reference.text);
                Outcome::Use(reference)
            }
            None => {
                log::debug!(
                    "voices: reference {name}: the game has less than {} s of usable clips",
                    cloning::MIN_SECONDS
                );
                Outcome::NotEnoughAudio
            }
        })
    }
}

/// Give the voice `original` in `[actors]` to each character with a reference of its own, and to its copies, if
/// voices.toml does not set them. Return the number of these characters (without the copies).
fn add_unique_actors(
    vcfg: &mut VoiceConfig,
    found: &BTreeMap<String, Reference>,
    copies: &BTreeMap<String, String>,
) -> usize {
    let mut unique = 0;
    for name in found.keys().filter(|n| !cloning::is_group(n)) {
        let ids = std::iter::once(name).chain(copies.iter().filter(|(_, f)| *f == name).map(|(c, _)| c));
        for id in ids {
            if !vcfg.actors.contains_key(id) {
                vcfg.actors.insert(id.clone(), ORIGINAL.to_string());
                unique += usize::from(id == name);
            }
        }
    }
    unique
}

/// The designed voices of `dir` (`designed_dir` in `[cloning]`) by reference name: `<name>.wav` and `<name>.txt`
/// for each name, with the name as `cloning::file_name`. A copy of a character gets the name of its first ID.
/// Stop if a file name is not a reference name of the load order, or a clip is not usable.
fn designed_references(
    order: &LoadOrder,
    dir: &Path,
    copies: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Reference>> {
    if !dir.is_dir() {
        bail!("designed_dir in [cloning] is not a folder: {}", dir.display());
    }
    let names = reference_names(order);
    let mut found = BTreeMap::new();
    for wav in sorted_dir(dir).into_iter().filter(|p| p.is_file() && ext_lower(p) == "wav") {
        let file = file_name(&wav);
        let name = match names.get(&file_stem(&wav).to_lowercase()) {
            Some(Some(name)) => copies.get(name).unwrap_or(name),
            Some(None) => bail!(
                "{}: more than one race and sex or actor ID has this file name. Give the voice to the characters in \
                 [actors] of voices.toml",
                wav.display()
            ),
            None => bail!(
                "{}: the file name is not a race and sex or the ID of an NPC or creature of the load order. Write the \
                 name in lower case, with '-' for each character that is not a letter, a digit or '_', for example \
                 dark-elf-m.wav for \"dark elf/m\"",
                wav.display()
            ),
        };
        let txt = wav.with_extension("txt");
        let (audio, transcript) = (read_designed(&wav)?, read_designed(&txt)?);
        let reference = cloning::designed(name, &audio, &String::from_utf8_lossy(&transcript))
            .map_err(|err| Error::new(format!("{}: {err}", wav.display())))?;
        log::info!("voices: reference {name}: {:.1} s, designed ({file})", reference.seconds);
        found.insert(name.clone(), reference);
    }
    Ok(found)
}

/// A file of a designed voice. Stop if it is missing or too large.
fn read_designed(path: &Path) -> Result<Vec<u8>> {
    if !path.is_file() {
        bail!("{} is missing: a designed voice needs a WAV clip and its transcript", path.display());
    }
    if fs::metadata(path).ctx(path)?.len() > MAX_DESIGNED_BYTES {
        bail!("{} is larger than {} MB", path.display(), MAX_DESIGNED_BYTES >> 20);
    }
    fs::read(path).ctx(path)
}

/// The reference names of the load order (each race with each sex, and the NPC and creature IDs) by their
/// `cloning::file_name`. None if more than one name has that file name.
fn reference_names(order: &LoadOrder) -> HashMap<String, Option<String>> {
    let sexes = [Sex::Male, Sex::Female];
    let races = order.names.races.keys().flat_map(|r| sexes.map(|s| cloning::group_name(r, s.dir())));
    let npc_groups = order.npcs.values().map(|n| cloning::group_name(&n.race, n.sex.dir()));
    let ids = order.npcs.keys().chain(&order.creatures).cloned();
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    for name in races.chain(npc_groups).chain(ids) {
        names
            .entry(cloning::file_name(&name))
            .and_modify(|known| {
                if known.as_ref() != Some(&name) {
                    *known = None;
                }
            })
            .or_insert(Some(name));
    }
    names
}

/// The clips of `[cloning.references]` by reference name. A copy of a character gets the name of its first ID.
/// Stop if a name is not a race and sex or an actor, or a file is not a usable voiced line of the load order.
fn picked_clips(
    order: &LoadOrder,
    vcfg: &VoiceConfig,
    all: &BTreeMap<String, Vec<Clip>>,
    copies: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<Clip>>> {
    let mut picked = BTreeMap::new();
    let said = if vcfg.cloning.references.is_empty() { Vec::new() } else { cloning::script_clips(order) };
    for (name, files) in &vcfg.cloning.references {
        if !cloning::is_group(name) && !order.npcs.contains_key(name) && !order.creatures.contains(name) {
            bail!(
                "\"{name}\" in [cloning.references] is not a race and sex (for example \"dark elf/m\") or the ID of \
                 an NPC or creature"
            );
        }
        match cloning::pick(all, &said, files) {
            Ok(list) => {
                picked.insert(copies.get(name).cloned().unwrap_or_else(|| name.clone()), list);
            }
            Err(unknown) => bail!(
                "These files of \"{name}\" in [cloning.references] are not voiced lines of the load order that mwpipe \
                 can use (a greeting, a topic or a Say in a script, with 3 or more words and no text macros):\n  {}",
                unknown.join("\n  ")
            ),
        }
    }
    Ok(picked)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// voices.toml with `[cloning]` and the rest. Reference clips have 12 s, a unique character needs 8 s.
    fn cfg(cloning: &str, rest: &str) -> VoiceConfig {
        let text = format!(
            "[tts]\nendpoint = \"http://x\"\n[cloning]\nreference_seconds = 12\nunique_min_seconds = 8\n{cloning}\n{rest}\n"
        );
        VoiceConfig::parse(&text).unwrap()
    }

    fn clip(text: &str) -> Clip {
        Clip { rank: 1, sound: format!("vo/{text}.mp3"), text: text.to_string() }
    }

    fn reference(name: &str, text: &str, seconds: f32) -> Reference {
        Reference { name: name.into(), wav: Vec::new(), text: text.into(), seconds, hash: "h".into() }
    }

    /// The names that want a reference, and if each one is explicit.
    #[rstest]
    #[case::unique_actors("", "", &[("a", false), ("b", false)])]
    #[case::no_unique_actors("unique_actors = false", "", &[])]
    #[case::group_voice("unique_actors = false", "[voices]\ndefault = \"original\"", &[("dark elf/m", false)])]
    #[case::actor_voice("unique_actors = false", "[actors]\na = \"original\"", &[("a", true)])]
    #[case::copy_voice("unique_actors = false", "[actors]\nc = \"original\"", &[("b", true)])]
    #[case::hand_picked("unique_actors = false\n[cloning.references]\na = [\"vo/x.mp3\"]", "", &[("a", true)])]
    fn the_settings_select_the_references(
        #[case] cloning: &str,
        #[case] rest: &str,
        #[case] expected: &[(&str, bool)],
    ) {
        let vcfg = cfg(cloning, rest);
        let picked = if cloning.contains("references") {
            BTreeMap::from([("a".to_string(), vec![clip("picked")])])
        } else {
            BTreeMap::new()
        };
        let copies = BTreeMap::from([("c".to_string(), "b".to_string())]);
        let rules = ReferenceRules::new(&vcfg, &picked, &copies);
        let clips = [clip("game")];
        let found: Vec<(&str, bool)> = ["a", "b", "dark elf/m"]
            .into_iter()
            .filter_map(|name| rules.wants(name, &clips).map(|want| (name, want.explicit)))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn hand_picked_clips_replace_the_clips_of_the_game() {
        let vcfg = cfg("", "");
        let picked = BTreeMap::from([("a".to_string(), vec![clip("one"), clip("two")])]);
        let copies = BTreeMap::new();
        let rules = ReferenceRules::new(&vcfg, &picked, &copies);
        let want = rules.wants("a", &[]).unwrap();
        assert_eq!((want.clips, want.seconds, want.hand_picked), (&picked["a"][..], 60.0, true));
        assert_eq!(rules.wants("b", &[]).unwrap().seconds, 12.0);
    }

    #[rstest]
    #[case::long_enough("b", "", Some(9.0), Some(Outcome::Use(reference("b", "x", 9.0))))]
    #[case::too_short("b", "", Some(5.0), Some(Outcome::TooShort))]
    #[case::short_but_explicit(
        "b",
        "[actors]\nb = \"original\"",
        Some(5.0),
        Some(Outcome::Use(reference("b", "x", 5.0)))
    )]
    #[case::short_group(
        "nord/m",
        "[voices]\ndefault = \"original\"",
        Some(5.0),
        Some(Outcome::Use(reference("nord/m", "x", 5.0)))
    )]
    #[case::no_audio("b", "", None, Some(Outcome::NotEnoughAudio))]
    #[case::no_hand_picked_audio("a", "", None, None)]
    #[case::hand_picked("a", "", Some(2.0), Some(Outcome::Use(reference("a", "x", 2.0))))]
    fn the_length_of_a_reference_decides_its_use(
        #[case] name: &str,
        #[case] rest: &str,
        #[case] seconds: Option<f32>,
        #[case] expected: Option<Outcome>,
    ) {
        let vcfg = cfg("", rest);
        let picked = BTreeMap::from([("a".to_string(), vec![clip("x")])]);
        let copies = BTreeMap::new();
        let rules = ReferenceRules::new(&vcfg, &picked, &copies);
        let clips = [clip("x")];
        let want = rules.wants(name, &clips).unwrap();
        let outcome = rules.accept(name, &want, seconds.map(|s| reference(name, "x", s)));
        assert_eq!(outcome.ok(), expected);
    }

    #[test]
    fn unique_characters_and_their_copies_get_the_voice_original() {
        let mut vcfg = cfg("", "[actors]\nb = \"hero\"");
        let found = BTreeMap::from([
            ("a".to_string(), reference("a", "x", 9.0)),
            ("b".to_string(), reference("b", "x", 9.0)),
            ("nord/m".to_string(), reference("nord/m", "x", 9.0)),
        ]);
        let copies = BTreeMap::from([("a2".to_string(), "a".to_string())]);
        assert_eq!(add_unique_actors(&mut vcfg, &found, &copies), 1);
        let actors: Vec<(&str, &str)> = vcfg.actors.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(actors, [("a", "original"), ("a2", "original"), ("b", "hero")]);
    }
}
