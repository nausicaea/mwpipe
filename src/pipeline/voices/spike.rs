//! Spike of issue #100 (ADR-0017, "Measure first, on a spike branch"). Do not merge this code.
//!
//! - `timed`: the time of each phase of the scan.
//! - `write_references`: the reference clips and their words, for `scripts/spike-transcripts.py`.
//! - `report_text_rules`: the number of lines that each text rule of ADR-0018 changes.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use indexmap::IndexMap;
use regex::Regex;

use crate::tes3::{for_each_record, subrecords, zstring};
use crate::util::{Context, Result};
use crate::voices::Dir;
use crate::voices::cloning::Reference;
use crate::voices::config::VoiceConfig;
use crate::voices::generate::Job;
use crate::voices::records::LoadOrder;
use crate::voices::text::MACRO;

/// Do `work` and log its time.
pub(super) fn timed<T>(phase: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = work();
    log::info!("voices: spike: phase {phase}: {:.3} s", start.elapsed().as_secs_f64());
    out
}

/// Write each reference clip (`<name>.wav`) and its words (`<name>.txt`) to `spike/` in the directory of
/// `[cloning]` (default `/references`, the bind mount `TTS_REFERENCE_DIR`). Do nothing if the directory is missing.
pub(super) fn write_references(references: &BTreeMap<String, Reference>, vcfg: &VoiceConfig) -> Result<()> {
    let root = vcfg.cloning.directory.clone().unwrap_or_else(|| PathBuf::from("/references"));
    if !root.is_dir() {
        log::info!("voices: spike: {} is missing, thus no reference clips are written", root.display());
        return Ok(());
    }
    let dir = root.join("spike");
    fs::create_dir_all(&dir).ctx(&dir)?;
    for reference in references.values() {
        let name = reference.file_name();
        write(&dir.join(format!("{name}.wav")), &reference.wav)?;
        write(&dir.join(format!("{name}.txt")), reference.text.as_bytes())?;
    }
    log::info!("voices: spike: {} reference clips written to {}", references.len(), dir.display());
    Ok(())
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).ctx(path)
}

/// The IDs (lower case) of the GLOB records of the plugins.
pub(super) fn globals(plugins: &[PathBuf]) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    for path in plugins {
        for_each_record(path, &[b"GLOB"], |_, _, data| {
            if let Some((_, body)) = subrecords(data).find(|(tag, _)| *tag == b"NAME") {
                found.insert(zstring(body).to_lowercase());
            }
        })?;
    }
    Ok(found)
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// The stage directions of ADR-0018: a balanced span with its text, for each type of bracket.
static BRACKETS: LazyLock<[(&str, Regex); 5]> = LazyLock::new(|| {
    [
        ("(...)", re(r"\([^()]*\)")),
        ("[...]", re(r"\[[^\[\]]*\]")),
        ("*...*", re(r"\*[^*\n]+\*")),
        ("<...>", re(r"<[^<>]*>")),
        ("{...}", re(r"\{[^{}]*\}")),
    ]
});
/// `%PCName` next to a comma: a form of address.
static PCNAME_ADDRESS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i),[ \t]*%pcname\b|%pcname\b[ \t]*,"));
static PCNAME: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)%pcname\b"));
/// An article before a macro in the original text.
static ARTICLE_MACRO: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(a|an)[ \t]+%\w+"));
static ARTICLE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)\b(a|an)\s+([a-z]+)"));
static LETTER: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z]"));

/// The rules that one line triggers. `text`: the text of the plugin. `spoken`: the text that the step sends now.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Hits {
    /// The types of bracket with a balanced span.
    pub brackets: Vec<&'static str>,
    /// The line has no letter after the removal of the stage directions.
    pub empty: bool,
    pub pcname_address: bool,
    pub pcname_sentence: bool,
    pub global: bool,
    /// The spoken text has an incorrect "a" or "an" before the value of a macro.
    pub article: bool,
}

impl Hits {
    pub(super) fn of(text: &str, spoken: &str, globals: &HashSet<String>) -> Hits {
        let brackets: Vec<&str> = BRACKETS.iter().filter(|(_, re)| re.is_match(text)).map(|(name, _)| *name).collect();
        let mut stripped = text.to_string();
        for (_, re) in BRACKETS.iter() {
            stripped = re.replace_all(&stripped, "").into_owned();
        }
        let address = PCNAME_ADDRESS.find_iter(text).count();
        Hits {
            empty: !brackets.is_empty() && !LETTER.is_match(&stripped),
            brackets,
            pcname_address: address > 0,
            pcname_sentence: PCNAME.find_iter(text).count() > address,
            global: MACRO.captures_iter(text).any(|c| globals.contains(&c[1].to_lowercase())),
            article: ARTICLE_MACRO.is_match(text) && ARTICLE.captures_iter(spoken).any(|c| wrong_article(&c[1], &c[2])),
        }
    }

    /// The rule changes the text with no setting in voices.toml: the first run after the update makes the line
    /// again.
    fn changes_without_setting(&self) -> bool {
        !self.brackets.is_empty() || self.article
    }
}

/// "a apple", "an pear". A simple rule: a vowel letter wants "an".
fn wrong_article(article: &str, word: &str) -> bool {
    let vowel = word.chars().next().is_some_and(|c| "aeiouAEIOU".contains(c));
    article.eq_ignore_ascii_case("an") != vowel
}

/// The counts of the text rules over the lines (info IDs) of the jobs.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Counts {
    pub lines: usize,
    pub brackets: BTreeMap<&'static str, usize>,
    pub empty: usize,
    pub pcname_address: usize,
    pub pcname_sentence: usize,
    pub global: usize,
    pub article: usize,
    pub without_setting: usize,
    /// The number of jobs (files) of the lines that the first run makes again.
    pub without_setting_files: usize,
}

pub(super) fn count(order: &LoadOrder, jobs: &IndexMap<Dir, Job>, globals: &HashSet<String>) -> Counts {
    let mut counts = Counts::default();
    let mut seen = HashSet::new();
    let mut again = HashSet::new();
    for job in jobs.values() {
        let Some(info) = job.path.last().and_then(|id| order.infos.get(id)) else { continue };
        let hits = Hits::of(&info.text, &job.text, globals);
        if hits.changes_without_setting() {
            counts.without_setting_files += 1;
            again.insert(info.id.as_str());
        }
        if !seen.insert(info.id.as_str()) {
            continue;
        }
        counts.lines += 1;
        for bracket in &hits.brackets {
            *counts.brackets.entry(bracket).or_default() += 1;
        }
        counts.empty += usize::from(hits.empty);
        counts.pcname_address += usize::from(hits.pcname_address);
        counts.pcname_sentence += usize::from(hits.pcname_sentence);
        counts.global += usize::from(hits.global);
    }
    // the article depends on the speaker: count a line if one of its jobs has an incorrect article
    let articles: HashSet<&str> = jobs
        .values()
        .filter_map(|job| {
            let info = order.infos.get(job.path.last()?)?;
            Hits::of(&info.text, &job.text, globals).article.then_some(info.id.as_str())
        })
        .collect();
    counts.article = articles.len();
    counts.without_setting = again.len();
    counts
}

/// Log the counts of the text rules of ADR-0018, and with `-v` each line.
pub(super) fn report_text_rules(order: &LoadOrder, jobs: &IndexMap<Dir, Job>, plugins: &[PathBuf]) -> Result<()> {
    let globals = globals(plugins)?;
    let counts = count(order, jobs, &globals);
    log::info!(
        "voices: spike: text rules over {} lines ({} files), {} GLOB records",
        counts.lines,
        jobs.len(),
        globals.len()
    );
    for (bracket, lines) in &counts.brackets {
        log::info!("voices: spike:   stage direction {bracket:<6} {lines:>6} lines");
    }
    log::info!("voices: spike:   no letter after removal {:>6} lines", counts.empty);
    log::info!("voices: spike:   %PCName, form of address {:>5} lines", counts.pcname_address);
    log::info!("voices: spike:   %PCName in a sentence    {:>5} lines", counts.pcname_sentence);
    log::info!("voices: spike:   %Global                  {:>5} lines", counts.global);
    log::info!("voices: spike:   \"a\"/\"an\" correction     {:>5} lines", counts.article);
    log::info!(
        "voices: spike:   changed with no setting  {:>5} lines ({} files that the first run makes again)",
        counts.without_setting,
        counts.without_setting_files
    );
    let mut logged = HashSet::new();
    for job in jobs.values() {
        let Some(info) = job.path.last().and_then(|id| order.infos.get(id)) else { continue };
        let hits = Hits::of(&info.text, &job.text, &globals);
        if hits != Hits::default() && logged.insert((info.id.as_str(), hits.article)) {
            log::debug!("voices: spike: {} {:?}: {:?} -> {:?}", info.id, hits, info.text, job.text);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn hits(text: &str, spoken: &str) -> Hits {
        Hits::of(text, spoken, &HashSet::from(["daysleft".to_string()]))
    }

    #[rstest]
    #[case::round("(He laughs.) Fine.", &["(...)"], false)]
    #[case::square("[Angry] Go away.", &["[...]"], false)]
    #[case::star("*sigh* Yes.", &["*...*"], false)]
    #[case::angle("<Hello> there.", &["<...>"], false)]
    #[case::curly("{Bow} Sera.", &["{...}"], false)]
    #[case::only_direction("(She ignores you.)", &["(...)"], true)]
    #[case::unbalanced("A ( b.", &[], false)]
    #[case::two_types("(a) [b] c", &["(...)", "[...]"], false)]
    fn stage_directions(#[case] text: &str, #[case] brackets: &[&str], #[case] empty: bool) {
        let found = hits(text, text);
        assert_eq!((found.brackets.as_slice(), found.empty), (brackets, empty));
    }

    #[rstest]
    #[case::address("Greetings, %PCName.", true, false)]
    #[case::address_first("%PCName, come here.", true, false)]
    #[case::sentence("Like %PCName helped me.", false, true)]
    #[case::both("Ah, %PCName. I know %PCName well.", true, true)]
    #[case::none("Hello.", false, false)]
    fn pcname(#[case] text: &str, #[case] address: bool, #[case] sentence: bool) {
        let found = hits(text, text);
        assert_eq!((found.pcname_address, found.pcname_sentence), (address, sentence));
    }

    #[rstest]
    #[case::global("Only %DaysLeft days.", "Only days.", true, false)]
    #[case::not_global("I am %Name.", "I am Fargoth.", false, false)]
    #[case::wrong("A %PCRace, I see.", "A outlander, I see.", false, true)]
    #[case::right("A %PCClass, I see.", "A warrior, I see.", false, false)]
    #[case::no_macro("A apple.", "A apple.", false, false)]
    fn macros(#[case] text: &str, #[case] spoken: &str, #[case] global: bool, #[case] article: bool) {
        let found = hits(text, spoken);
        assert_eq!((found.global, found.article), (global, article));
    }
}
