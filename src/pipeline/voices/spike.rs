//! Spike of issue #100 (ADR-0017, "Measure first, on a spike branch"). Do not merge this code.
//!
//! - `timed`: the time of each phase of the scan.
//! - `write_voiced_lines`: a sample of the voiced lines of the game and their texts, for
//!   `scripts/spike-transcripts.py`.
//! - `report_text_rules`: the number of lines that each text rule of ADR-0018 changes.
//! - `write_listening_test`: blind pairs of a file of the server and its LAME encoding (ADR-0019).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use indexmap::IndexMap;
use regex::Regex;

use crate::tes3::{for_each_record, subrecords, zstring};
use crate::util::hex;
use crate::util::{Context, Result, file_name, sorted_dir};
use crate::voices::Dir;
use crate::voices::audio::{self, decode_line, encode_mp3, needs_gain};
use crate::voices::cloning::{self, Clip, Sounds};
use crate::voices::config::{DEFAULT_MACROS, VoiceConfig};
use crate::voices::generate::{Job, is_cache_name};
use crate::voices::records::LoadOrder;
use crate::voices::text::MACRO;
use sha2::{Digest, Sha256};

/// Do `work` and log its time.
pub(super) fn timed<T>(phase: &str, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = work();
    log::info!("voices: spike: phase {phase}: {:.3} s", start.elapsed().as_secs_f64());
    out
}

/// The folder `spike/` in the directory of `[cloning]` (default `/references`, the bind mount
/// `TTS_REFERENCE_DIR`), or None if the directory is missing.
pub(super) fn spike_dir(vcfg: Option<&VoiceConfig>) -> Option<PathBuf> {
    let root = vcfg.and_then(|v| v.cloning.directory.clone()).unwrap_or_else(|| PathBuf::from("/references"));
    if !root.is_dir() {
        log::info!("voices: spike: {} is missing, thus the spike writes no files", root.display());
        return None;
    }
    Some(root.join("spike"))
}

/// The number of voiced lines in the sample of the transcripts.
pub(super) const VOICED_LINES: usize = 300;

/// Write a sample of `count` voiced lines of the game to `dir`: the lines that a reference clip can use
/// (`cloning::find_clips`), from the data directories and the BSAs. The sample is the same on each run: the
/// lines with the lowest SHA-256 of their sound path. For each line, `<sound>.mp3` is the file of the game and
/// `<sound>.txt` is the text that a reference sends with it. `lines.tsv` gives the speaker and the sound path.
/// Return the sound paths of the sample.
pub(super) fn write_voiced_lines(order: &LoadOrder, sounds: &Sounds, dir: &Path, count: usize) -> Result<Vec<String>> {
    let mut lines: BTreeMap<String, (String, Clip)> = BTreeMap::new();
    for (name, clips) in cloning::find_clips(order) {
        for clip in clips {
            let order_key = hex(&Sha256::digest(clip.sound.as_bytes()));
            lines.entry(order_key).or_insert_with(|| (name.clone(), clip));
        }
    }
    let mut written = Vec::new();
    let mut tsv = String::from("file\tspeaker\tsound\n");
    for (speaker, clip) in lines.into_values() {
        if written.len() == count {
            break;
        }
        // a line whose file is in no data directory and no BSA is not in the sample
        let Some(data) = sounds.read(&clip.sound) else { continue };
        if written.is_empty() {
            fs::create_dir_all(dir).ctx(dir)?;
        }
        let file = cloning::file_name(clip.sound.trim_end_matches(".mp3"));
        write(&dir.join(format!("{file}.mp3")), &data?)?;
        write(&dir.join(format!("{file}.txt")), clip.text.as_bytes())?;
        tsv.push_str(&format!("{file}\t{speaker}\t{}\n", clip.sound));
        written.push(clip.sound);
    }
    if !written.is_empty() {
        write(&dir.join("lines.tsv"), tsv.as_bytes())?;
    }
    log::info!("voices: spike: {} voiced lines written to {}", written.len(), dir.display());
    Ok(written)
}

/// True if the text of a clip has no lower-case letter: a marker of a plugin ("BEGIN OLD EBONHEART HELLOS"),
/// not a line.
fn is_marker(text: &str) -> bool {
    !text.chars().any(char::is_lowercase)
}

/// Log the number of clips whose text is a marker, and with `-v` each of them. Returns the number.
pub(super) fn report_markers(order: &LoadOrder) -> usize {
    let mut sounds = HashSet::new();
    let mut markers = 0;
    for (name, clips) in cloning::find_clips(order) {
        for clip in clips {
            if !sounds.insert(clip.sound.clone()) {
                continue;
            }
            if is_marker(&clip.text) {
                markers += 1;
                log::debug!("voices: spike: marker {name} {}: {:?}", clip.sound, clip.text);
            }
        }
    }
    log::info!("voices: spike: {markers} of {} clips have a text with no lower-case letter", sounds.len());
    markers
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).ctx(path)
}

/// The number of pairs of the listening test.
pub(super) const LISTENING_PAIRS: usize = 20;

/// One pair of the listening test: the cache key and the letter (`a` or `b`) of the LAME file.
#[derive(Debug, PartialEq)]
pub(super) struct Pair {
    pub key: String,
    pub lame: char,
}

/// Write the listening test of ADR-0019 to `dir`: for the first `count` files of the cache (by cache key) that
/// still have the level of the server, `NN-a.mp3` and `NN-b.mp3` are the file of the server and its LAME encoding
/// at the same level, in an order that the key gives. `NN-normalized.mp3` is the file that `voices normalize`
/// makes. `index.html` plays the pairs and shows the answers at the end. `answers.txt` has the answers too.
///
/// The LAME file is a second encoding of the MP3 file of the server. A new line has only one encoding (WAV →
/// LAME), thus the test shows the worst case.
pub(super) fn write_listening_test(cache: &Path, dir: &Path, count: usize) -> Result<Vec<Pair>> {
    let files = if cache.is_dir() { sorted_dir(cache) } else { Vec::new() };
    let mut pairs = Vec::new();
    for path in files.iter().filter(|p| is_cache_name(&file_name(p))) {
        if pairs.len() == count {
            break;
        }
        let server = fs::read(path).ctx(path)?;
        // a file of `voices normalize` or of a run after ADR-0019 has no file of the server
        let Ok(pcm) = decode_line(&server) else { continue };
        if !needs_gain(audio::peak(&pcm.samples)) {
            continue;
        }
        if pairs.is_empty() {
            fs::create_dir_all(dir).ctx(dir)?;
        }
        let key = file_name(path).trim_end_matches(".mp3").to_string();
        let lame = encode_mp3(&pcm)?;
        let mut loud = pcm;
        audio::normalize(&mut loud);
        let n = pairs.len() + 1;
        // the hex digits of the key are random: the parity of the first digit gives the order
        let pair = Pair {
            lame: if u8::from_str_radix(&key[..1], 16).unwrap_or(0).is_multiple_of(2) { 'a' } else { 'b' },
            key,
        };
        let (a, b) = if pair.lame == 'a' { (&lame, &server) } else { (&server, &lame) };
        write(&dir.join(format!("{n:02}-a.mp3")), a)?;
        write(&dir.join(format!("{n:02}-b.mp3")), b)?;
        write(&dir.join(format!("{n:02}-normalized.mp3")), &encode_mp3(&loud)?)?;
        pairs.push(pair);
    }
    if pairs.is_empty() {
        log::info!("voices: spike: the cache has no file with the level of the server: no listening test");
        return Ok(pairs);
    }
    let answers: String = pairs
        .iter()
        .enumerate()
        .map(|(i, p)| format!("{:02} LAME={} {}\n", i + 1, p.lame.to_ascii_uppercase(), p.key))
        .collect();
    write(&dir.join("answers.txt"), answers.as_bytes())?;
    write(&dir.join("index.html"), listening_page(&pairs).as_bytes())?;
    log::info!("voices: spike: {} pairs for the listening test in {}", pairs.len(), dir.display());
    Ok(pairs)
}

/// The page of the listening test.
fn listening_page(pairs: &[Pair]) -> String {
    let rows: String = (1..=pairs.len())
        .map(|n| {
            format!(
                "<tr><td>{n:02}</td><td><audio controls src=\"{n:02}-a.mp3\"></audio></td>\
                 <td><audio controls src=\"{n:02}-b.mp3\"></audio></td><td>\
                 <label><input type=\"radio\" name=\"p{n}\" value=\"a\"> A</label> \
                 <label><input type=\"radio\" name=\"p{n}\" value=\"b\"> B</label> \
                 <label><input type=\"radio\" name=\"p{n}\" value=\"same\" checked> No difference</label></td>\
                 <td class=\"answer\" id=\"r{n}\"></td></tr>\n"
            )
        })
        .collect();
    let lame: String = pairs.iter().map(|p| format!("\"{}\",", p.lame)).collect();
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>Listening test: LAME and the server (ADR-0019)</title>
<style>body{{font-family:sans-serif;margin:2em}}td{{padding:.3em .6em}}.answer{{font-weight:bold}}</style></head>
<body><h1>Listening test: LAME and the server</h1>
<p>Each pair has the same line two times: one file from the TTS server, and the same audio encoded again with LAME
(64 kbps, mono). The two files have the same level. For each pair, select the file that sounds better, or
"No difference". Then click "Show the answers". Use headphones.</p>
<table><tr><th>Pair</th><th>A</th><th>B</th><th>Better</th><th>LAME</th></tr>
{rows}</table>
<p><button onclick="show()">Show the answers</button></p><p id="total"></p>
<script>
const lame = [{lame}];
function show() {{
  let better = 0, worse = 0, same = 0;
  lame.forEach((letter, i) => {{
    const pick = document.querySelector(`input[name="p${{i + 1}}"]:checked`).value;
    document.getElementById(`r${{i + 1}}`).textContent = letter.toUpperCase();
    if (pick === "same") same++; else if (pick === letter) better++; else worse++;
  }});
  document.getElementById("total").textContent =
    `LAME sounds better: ${{better}}. The server sounds better: ${{worse}}. No difference: ${{same}}.`;
}}
</script></body></html>
"#
    )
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
            global: MACRO.captures_iter(text).any(|c| {
                let key = c[1].to_lowercase();
                globals.contains(&key) && !is_game_macro(&key)
            }),
            article: ARTICLE_MACRO.is_match(text) && ARTICLE.captures_iter(spoken).any(|c| wrong_article(&c[1], &c[2])),
        }
    }

    /// The rule changes the text with no setting in voices.toml: the first run after the update makes the line
    /// again.
    fn changes_without_setting(&self) -> bool {
        !self.brackets.is_empty() || self.article
    }
}

/// A macro of the game (`%PCName` and the macros of `DEFAULT_MACROS`). The game has GLOB records with some of
/// these names (for example `PCRace`), but the text shows the value of the macro, not of the GLOB record.
fn is_game_macro(key: &str) -> bool {
    key == "pcname" || DEFAULT_MACROS.iter().any(|(name, _)| *name == key)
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

    use crate::testutil::{dir, touch};
    use crate::voices::audio::{Pcm, decode_mp3, peak};
    use tempfile::TempDir;

    /// An MP3 file of 0.5 s of a tone with the peak `amplitude`.
    fn tone(amplitude: f32) -> Vec<u8> {
        let samples = (0..12_000).map(|i| (i as f32 / 10.0).sin() * amplitude).collect();
        encode_mp3(&Pcm { rate: 24_000, samples }).unwrap()
    }

    /// The pairs use the first files of the server, by key. A file at the new peak, a damaged file and other
    /// files are not files of the server.
    #[rstest]
    fn listening_test_pairs_the_server_files_with_lame(dir: TempDir, #[values(1, 3)] count: usize) {
        let (cache, out) = (dir.path().join("cache"), dir.path().join("listening"));
        let key = |c: char| c.to_string().repeat(64);
        let server = [(key('1'), tone(0.3)), (key('a'), tone(0.05)), (key('c'), tone(1.0))];
        for (k, data) in &server {
            touch(&cache.join(format!("{k}.mp3")), data);
        }
        touch(&cache.join(format!("{}.mp3", key('0'))), &tone(0.891));
        touch(&cache.join(format!("{}.mp3", key('b'))), b"ID3");
        touch(&cache.join("other.mp3"), &tone(0.3));

        let pairs = write_listening_test(&cache, &out, count).unwrap();
        let expected = [(key('1'), 'b'), (key('a'), 'a'), (key('c'), 'a')];
        let expected: Vec<Pair> =
            expected[..count].iter().map(|(key, lame)| Pair { key: key.clone(), lame: *lame }).collect();
        assert_eq!(pairs, expected);
        for (n, pair) in pairs.iter().enumerate() {
            let n = n + 1;
            let server_letter = if pair.lame == 'a' { 'b' } else { 'a' };
            assert_eq!(fs::read(out.join(format!("{n:02}-{server_letter}.mp3"))).unwrap(), server[n - 1].1);
            let lame = decode_mp3(&fs::read(out.join(format!("{n:02}-{}.mp3", pair.lame))).unwrap()).unwrap();
            let original = decode_mp3(&server[n - 1].1).unwrap();
            assert!((peak(&lame.samples) - peak(&original.samples)).abs() < 0.05, "pair {n}: the same level");
            let loud = decode_mp3(&fs::read(out.join(format!("{n:02}-normalized.mp3"))).unwrap()).unwrap();
            assert!(!needs_gain(peak(&loud.samples)), "pair {n}: the new peak");
        }
        let page = fs::read_to_string(out.join("index.html")).unwrap();
        assert!(page.contains(&format!("{count:02}-b.mp3")) && !page.contains(&format!("{:02}-a.mp3", count + 1)));
        let answers = fs::read_to_string(out.join("answers.txt")).unwrap();
        assert_eq!(answers.lines().count(), count);
        assert!(answers.starts_with(&format!("01 LAME=B {}", key('1'))), "{answers}");
    }

    #[rstest]
    fn no_server_files_is_no_listening_test(dir: TempDir) {
        let cache = dir.path().join("cache");
        touch(&cache.join(format!("{}.mp3", "0".repeat(64))), &tone(0.891));
        assert!(write_listening_test(&cache, &dir.path().join("out"), 5).unwrap().is_empty());
        assert!(!dir.path().join("out").exists());
    }

    /// Three voiced lines: a loose file, a file in a BSA, and a line with no file (not in the sample).
    #[rstest]
    fn voiced_lines_are_a_fixed_sample_of_the_game_files(dir: TempDir, #[values(1, 5)] count: usize) {
        use crate::bsa::tests::bsa_with;
        use crate::voices::records::read_load_order;
        use crate::voices::records::tests::{dial, info, plugin};
        let line =
            |id: &str, text: &str| info(id, text, 0, &[(b"RNAM", "Nord"), (b"SNAM", &format!("Vo\\n\\m\\{id}.mp3"))]);
        let records = [
            dial("Hello", 1),
            line("loose", "Hello there, outlander."),
            line("packed", "What do you want, friend?"),
            line("gone", "This file is missing now."),
        ];
        let order = read_load_order(&[plugin(&dir.path().join("a.esm"), &records)]).unwrap();
        let data = dir.path().join("data");
        touch(&data.join("Sound/Vo/N/M/loose.mp3"), b"loose audio");
        let archive = touch(&data.join("a.bsa"), &bsa_with(&[("sound\\vo\\n\\m\\packed.mp3", b"packed audio")]));
        let sounds = Sounds::new(&[data], &[archive]);
        let out = dir.path().join("lines");

        let written = write_voiced_lines(&order, &sounds, &out, count).unwrap();
        let mut available = vec!["vo/n/m/loose.mp3".to_string(), "vo/n/m/packed.mp3".to_string()];
        available.sort_by_key(|sound| hex(&Sha256::digest(sound.as_bytes())));
        available.truncate(count);
        assert_eq!(written, available);
        for (sound, audio, text) in [
            ("loose", "loose audio", "Hello there, outlander."),
            ("packed", "packed audio", "What do you want, friend?"),
        ] {
            let file = format!("vo-n-m-{sound}");
            if written.contains(&format!("vo/n/m/{sound}.mp3")) {
                assert_eq!(fs::read_to_string(out.join(format!("{file}.mp3"))).unwrap(), audio);
                assert_eq!(fs::read_to_string(out.join(format!("{file}.txt"))).unwrap(), text);
            }
        }
        let tsv = fs::read_to_string(out.join("lines.tsv")).unwrap();
        assert_eq!(tsv.lines().count(), written.len() + 1);
        assert!(tsv.lines().skip(1).all(|l| l.split('\t').nth(1) == Some("nord/m")), "{tsv}");
        assert!(!out.join("vo-n-m-gone.mp3").exists());
    }

    fn hits(text: &str, spoken: &str) -> Hits {
        let globals = ["daysleft", "pcrace", "pcname"].map(String::from);
        Hits::of(text, spoken, &HashSet::from(globals))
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
    #[case::game_macro_with_a_glob("Another %PCRace, %PCName.", "Another outlander.", false, false)]
    #[case::wrong("A %PCRace, I see.", "A outlander, I see.", false, true)]
    #[case::right("A %PCClass, I see.", "A warrior, I see.", false, false)]
    #[case::no_macro("A apple.", "A apple.", false, false)]
    fn macros(#[case] text: &str, #[case] spoken: &str, #[case] global: bool, #[case] article: bool) {
        let found = hits(text, spoken);
        assert_eq!((found.global, found.article), (global, article));
    }

    #[rstest]
    #[case::marker("BEGIN OLD EBONHEART HELLOS", true)]
    #[case::shout("HALT!", true)]
    #[case::line("Not now, Nord.", false)]
    #[case::sound("*hic*", false)]
    fn a_text_with_no_lower_case_letter_is_a_marker(#[case] text: &str, #[case] expected: bool) {
        assert_eq!(is_marker(text), expected);
    }
}
