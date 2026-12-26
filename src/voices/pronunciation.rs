//! The pronunciation dictionary: `[pronunciation]` in `voices.toml` (ADR-0018, rules 5 and 6).

use std::collections::{BTreeMap, HashMap};

use regex::{Captures, Regex};
use serde::Deserialize;

use crate::bail;
use crate::util::{Error, Result};

use super::norm;
use super::target::Target;

/// The table for all speakers. A race or an actor with this ID cannot have a table.
const GLOBAL: &str = "global";

/// Words (as `key`) -> their spelling for the TTS service.
type Entries = BTreeMap<String, String>;

/// `[pronunciation.global]` and the tables for each speaker.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(try_from = "BTreeMap<String, Entries>")]
pub struct Pronunciation {
    global: Entries,
    /// Speaker (a key of `speaker_keys`) -> its entries.
    speakers: BTreeMap<String, Entries>,
}

/// The entries that apply to a speaker, and one pattern that finds them all.
#[derive(Debug, Default)]
struct Dictionary {
    entries: Entries,
    /// None if there are no entries.
    pattern: Option<Regex>,
}

/// The form of the words that the match compares: lower case, with one space between the words.
pub(super) fn key(words: &str) -> String {
    norm(words).to_lowercase()
}

/// The pattern that finds each of these words (as `key`) in a text: whole words, with any case and white space.
/// `[pronunciation]` and the filter `--keyword` use it, thus they find the same words.
pub(super) fn pattern<'a>(words: impl IntoIterator<Item = &'a str>) -> std::result::Result<Regex, regex::Error> {
    let words: Vec<String> = words.into_iter().map(|w| regex::escape(w).replace(' ', r"\s+")).collect();
    Regex::new(&format!(r"(?i)\b{{start-half}}(?:{})\b{{end-half}}", words.join("|")))
}

impl Dictionary {
    fn new(entries: Entries) -> Result<Dictionary> {
        if entries.is_empty() {
            return Ok(Dictionary::default());
        }
        // the regex takes the first alternative that matches: put the longest entry first
        let mut words: Vec<&str> = entries.keys().map(String::as_str).collect();
        words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
        match pattern(words) {
            Ok(pattern) => Ok(Dictionary { entries, pattern: Some(pattern) }),
            Err(err) => bail!("[pronunciation] has too many entries: {err}"),
        }
    }

    /// Replace all entries in one pass: a spelling is not replaced again.
    fn apply(&self, text: &str) -> String {
        let Some(pattern) = &self.pattern else { return text.to_string() };
        let spelling = |caps: &Captures| self.entries.get(&key(&caps[0])).unwrap_or(&caps[0].to_string()).clone();
        pattern.replace_all(text, spelling).into_owned()
    }
}

/// Check the entries of a table, and bring the words into the form of `key`.
fn entries(table: &str, raw: Entries) -> Result<Entries> {
    let mut entries = Entries::new();
    for (words, spelling) in raw {
        if words.trim().is_empty() || spelling.trim().is_empty() {
            bail!("\"{words}\" = \"{spelling}\" in [pronunciation.\"{table}\"] needs words and a spelling");
        }
        if entries.insert(key(&words), spelling.trim().to_string()).is_some() {
            bail!("[pronunciation.\"{table}\"] has \"{words}\" two times (upper and lower case are the same)");
        }
    }
    Ok(entries)
}

impl TryFrom<BTreeMap<String, Entries>> for Pronunciation {
    type Error = Error;

    fn try_from(mut tables: BTreeMap<String, Entries>) -> Result<Pronunciation> {
        let global = entries(GLOBAL, tables.remove(GLOBAL).unwrap_or_default())?;
        let mut speakers = BTreeMap::new();
        let mut all = global.clone();
        for (speaker, raw) in tables {
            let own = entries(&speaker, raw)?;
            all.extend(own.clone());
            if speakers.insert(speaker.to_lowercase(), own).is_some() {
                bail!("[pronunciation] has \"{speaker}\" two times (upper and lower case are the same)");
            }
        }
        // a speaker has a part of these entries: if this pattern is not too large, no pattern of a speaker is
        Dictionary::new(all)?;
        Ok(Pronunciation { global, speakers })
    }
}

/// The tables that apply to a target directory (the parts below Sound/Vo/AIV, without the file name), as
/// `VoiceConfig::voice_for` finds its voice. The most specific table is last: the race, "race/sex" and the actor, or
/// "creature" and the actor.
fn speaker_keys(dir: &[String]) -> Vec<String> {
    let Some(target) = Target::of(dir) else { return Vec::new() };
    let race = match target {
        Target::Npc { race, .. } => Some(race.clone()),
        Target::Creature(_) => None,
    };
    race.into_iter().chain([target.group()]).chain(target.actor().cloned()).collect()
}

impl Pronunciation {
    /// The speakers that have a table for this target directory. The most specific speaker is last.
    pub fn speakers_of(&self, dir: &[String]) -> Vec<&str> {
        let found = speaker_keys(dir);
        found.iter().filter_map(|k| self.speakers.get_key_value(k)).map(|(k, _)| k.as_str()).collect()
    }

    /// All speakers that have a table, in lower case.
    pub fn speakers(&self) -> impl Iterator<Item = &str> {
        self.speakers.keys().map(String::as_str)
    }
}

/// Applies the dictionary. It keeps the pattern of each group of speakers, because many files have the same one.
pub struct Speller<'a> {
    pronunciation: &'a Pronunciation,
    dictionaries: HashMap<Vec<&'a str>, Dictionary>,
}

impl<'a> Speller<'a> {
    pub fn new(pronunciation: &'a Pronunciation) -> Self {
        Speller { pronunciation, dictionaries: HashMap::new() }
    }

    /// The text with the spellings for the speaker of this target directory. A more specific table replaces the
    /// entries for the same words; the other entries stay.
    pub fn apply(&mut self, dir: &[String], text: &str) -> String {
        let speakers = self.pronunciation.speakers_of(dir);
        let dictionary = self.dictionaries.entry(speakers).or_insert_with_key(|speakers| {
            let mut entries = self.pronunciation.global.clone();
            for speaker in speakers {
                entries.extend(self.pronunciation.speakers[*speaker].clone());
            }
            Dictionary::new(entries).expect("try_from checked the pattern of all entries")
        });
        dictionary.apply(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn parse(text: &str) -> std::result::Result<Pronunciation, toml::de::Error> {
        toml::from_str(text)
    }

    const TABLES: &str = "[global]\n\"Dagoth\" = \"Daygoth\"\n\"Dagoth Ur\" = \"Daygoth Oor\"\nVivec = \"Vee-vek\"\n\
         Oor = \"wrong\"\n\"'wa\" = \"wah\"\n\"C.O.D.A.\" = \"coda\"\ncost = \"$1\"\n\
         [\"Dark Elf\"]\nvivec = \"race\"\nMephala = \"Mefala\"\n[\"dark elf/m\"]\nVivec = \"sex\"\n\
         [Vivec_God]\nVivec = \"actor\"\n[creature]\nVivec = \"beast\"\n";

    fn spell(tables: &str, dir: &str, text: &str) -> String {
        let dir: Vec<String> = dir.split('/').map(String::from).collect();
        Speller::new(&parse(tables).unwrap()).apply(&dir, text)
    }

    #[rstest]
    #[case::longest_first("nord/m", "Dagoth Ur is a Dagoth.", "Daygoth Oor is a Daygoth.")]
    #[case::part_of_a_longer_entry("nord/m", "Dagoth Urx", "Daygoth Urx")]
    #[case::whole_words("nord/m", "Vivecs, xVivec, Vivec_1.", "Vivecs, xVivec, Vivec_1.")]
    #[case::letter_with_accent("nord/m", "Vivecé", "Vivecé")]
    #[case::punctuation("nord/m", "(Vivec's) Vivec-Vivec", "(Vee-vek's) Vee-vek-Vee-vek")]
    #[case::case_insensitive("nord/m", "VIVEC and vivec", "Vee-vek and Vee-vek")]
    #[case::white_space("nord/m", "Dagoth\n Ur", "Daygoth Oor")]
    #[case::no_letter_at_the_edge("nord/m", "A 'wa of C.O.D.A. now", "A wah of coda now")]
    #[case::literal_spelling("nord/m", "The cost.", "The $1.")]
    #[case::other_race("nord/m", "Vivec, Mephala", "Vee-vek, Mephala")]
    #[case::race("dark elf/f", "Vivec, Mephala, Dagoth", "race, Mefala, Daygoth")]
    #[case::race_and_sex("dark elf/m", "Vivec, Mephala, Dagoth", "sex, Mefala, Daygoth")]
    #[case::actor("dark elf/m/vivec_god", "Vivec, Mephala, Dagoth", "actor, Mefala, Daygoth")]
    #[case::actor_without_a_table("dark elf/m/fargoth", "Vivec", "sex")]
    #[case::creatures("creature", "Vivec, Dagoth", "beast, Daygoth")]
    #[case::creature_without_a_table("creature/mudcrab", "Vivec", "beast")]
    #[case::creature_actor("creature/vivec_god", "Vivec, Dagoth", "actor, Daygoth")]
    fn apply(#[case] dir: &str, #[case] text: &str, #[case] expected: &str) {
        assert_eq!(spell(TABLES, dir, text), expected);
    }

    #[rstest]
    #[case::nothing("")]
    #[case::empty_table("[global]\n")]
    #[case::only_another_speaker("[other]\nVivec = \"x\"\n")]
    fn without_an_entry_the_text_stays(#[case] tables: &str) {
        assert_eq!(spell(tables, "nord/m", "Vivec  is here."), "Vivec  is here.");
    }

    #[rstest]
    #[case::same_words("[global]\nVivec = \"a\"\nvivec = \"b\"\n", "\"vivec\" two times")]
    #[case::same_speaker("[\"A\"]\n[a]\n", "has \"a\" two times")]
    #[case::no_words("[global]\n\" \" = \"a\"\n", "needs words and a spelling")]
    #[case::no_spelling("[n]\nVivec = \"\"\n", "[pronunciation.\"n\"] needs words and a spelling")]
    fn invalid(#[case] tables: &str, #[case] message: &str) {
        let err = parse(tables).unwrap_err();
        assert!(err.message().contains(message), "{err}");
    }
}
