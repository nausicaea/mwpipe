//! The pronunciation dictionary: `[pronunciation]` in `voices.toml` (ADR-0018, rules 5 and 6).

use std::collections::BTreeMap;

use regex::{Captures, Regex};
use serde::Deserialize;

use crate::bail;
use crate::util::{Error, Result};

use super::norm;

/// The table for all voices. No voice can have this name.
pub const GLOBAL: &str = "global";

/// Words (as `key`) -> their spelling for the TTS service.
type Entries = BTreeMap<String, String>;

/// `[pronunciation.global]` and the tables for each voice.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(try_from = "BTreeMap<String, Entries>")]
pub struct Pronunciation {
    global: Dictionary,
    /// Voice name in lower case -> the global entries with the entries of the voice.
    voices: BTreeMap<String, Dictionary>,
}

/// The entries that apply to a voice, and one pattern that finds them all.
#[derive(Debug, Clone, Default)]
struct Dictionary {
    entries: Entries,
    /// None if there are no entries.
    pattern: Option<Regex>,
}

/// The form of the words that the match compares: lower case, with one space between the words.
fn key(words: &str) -> String {
    norm(words).to_lowercase()
}

impl Dictionary {
    fn new(entries: Entries) -> Result<Dictionary> {
        if entries.is_empty() {
            return Ok(Dictionary::default());
        }
        // the regex takes the first alternative that matches: put the longest entry first
        let mut words: Vec<&String> = entries.keys().collect();
        words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
        let words: Vec<String> = words.iter().map(|w| regex::escape(w).replace(' ', r"\s+")).collect();
        let pattern = format!(r"(?i)\b{{start-half}}(?:{})\b{{end-half}}", words.join("|"));
        match Regex::new(&pattern) {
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
        let mut voices = BTreeMap::new();
        for (voice, raw) in tables {
            let mut all = global.clone();
            all.extend(entries(&voice, raw)?);
            if voices.insert(voice.to_lowercase(), Dictionary::new(all)?).is_some() {
                bail!("[pronunciation] has the voice \"{voice}\" two times (upper and lower case are the same)");
            }
        }
        Ok(Pronunciation { global: Dictionary::new(global)?, voices })
    }
}

impl Pronunciation {
    /// The text with the spellings for this voice (its name, without `original:`).
    pub fn apply(&self, voice: &str, text: &str) -> String {
        self.voices.get(&voice.to_lowercase()).unwrap_or(&self.global).apply(text)
    }

    /// The names of the voices that have a table, in lower case.
    pub fn voices(&self) -> impl Iterator<Item = &str> {
        self.voices.keys().map(String::as_str)
    }
}

/// Stop if a voice has the name of the global table.
pub fn check_voice_names<'a>(mut names: impl Iterator<Item = &'a String>) -> Result<()> {
    if names.any(|name| name.eq_ignore_ascii_case(GLOBAL)) {
        bail!(
            "A voice has the name \"{GLOBAL}\", but [pronunciation.{GLOBAL}] of voices.toml is for all voices. Use a \
             voice with a different name"
        );
    }
    Ok(())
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
         [\"Dark Elf/m\"]\nvivec = \"Vivvek\"\nMephala = \"Mefala\"\n";

    #[rstest]
    #[case::longest_first("n", "Dagoth Ur is a Dagoth.", "Daygoth Oor is a Daygoth.")]
    #[case::part_of_a_longer_entry("n", "Dagoth Urx", "Daygoth Urx")]
    #[case::whole_words("n", "Vivecs, xVivec, Vivec_1.", "Vivecs, xVivec, Vivec_1.")]
    #[case::letter_with_accent("n", "Vivecé", "Vivecé")]
    #[case::punctuation("n", "(Vivec's) Vivec-Vivec", "(Vee-vek's) Vee-vek-Vee-vek")]
    #[case::case_insensitive("n", "VIVEC and vivec", "Vee-vek and Vee-vek")]
    #[case::white_space("n", "Dagoth\n Ur", "Daygoth Oor")]
    #[case::no_letter_at_the_edge("n", "A 'wa of C.O.D.A. now", "A wah of coda now")]
    #[case::literal_spelling("n", "The cost.", "The $1.")]
    #[case::voice_replaces_global("dark elf/m", "Vivec, Mephala, Dagoth", "Vivvek, Mefala, Daygoth")]
    #[case::voice_name_case("DARK ELF/M", "Vivec", "Vivvek")]
    #[case::other_voice("dark elf/f", "Vivec, Mephala", "Vee-vek, Mephala")]
    fn apply(#[case] voice: &str, #[case] text: &str, #[case] expected: &str) {
        assert_eq!(parse(TABLES).unwrap().apply(voice, text), expected);
    }

    #[rstest]
    #[case::nothing("")]
    #[case::empty_table("[global]\n")]
    #[case::only_a_voice("[other]\nVivec = \"x\"\n")]
    fn without_an_entry_the_text_stays(#[case] tables: &str) {
        assert_eq!(parse(tables).unwrap().apply("n", "Vivec  is here."), "Vivec  is here.");
    }

    #[rstest]
    #[case::same_words("[global]\nVivec = \"a\"\nvivec = \"b\"\n", "\"vivec\" two times")]
    #[case::same_voice("[\"A\"]\n[a]\n", "the voice \"a\" two times")]
    #[case::no_words("[global]\n\" \" = \"a\"\n", "needs words and a spelling")]
    #[case::no_spelling("[n]\nVivec = \"\"\n", "[pronunciation.\"n\"] needs words and a spelling")]
    fn invalid(#[case] tables: &str, #[case] message: &str) {
        let err = parse(tables).unwrap_err();
        assert!(err.message().contains(message), "{err}");
    }
}
