//! The jobs of the voices step: the voice, the text and the cache key of each file in the plan.

use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;
use serde::Serialize;

use super::cache::{Job, cache_key};
use super::config::{ORIGINAL, SKIP, VoiceConfig};
use super::estimate::{ALL_SOURCES, by_source};
use super::pronunciation::Speller;
use super::records::{Info, LoadOrder, Names, Npc};
use super::target::Target;
use super::{Dir, Plan, text};
use crate::util::{Align, Reports, Table};

/// Return true if the target is in a rank directory of the player: `.../<faction>/<rank>/<info>`.
fn is_rank_file(target: &[String]) -> bool {
    target.len() >= 5 && target[target.len() - 2].parse::<u8>().is_ok()
}

/// The reference of a target directory with the voice `original`: the actor of an actor directory (if voices.toml
/// gives it `original`), the creature, or the race and sex.
fn reference_name(directory: &[String], cfg: &VoiceConfig) -> Option<String> {
    let original = |actor: &String| cfg.actors.get(actor).is_some_and(|v| v == ORIGINAL);
    match Target::of(directory)? {
        Target::Creature(actor) => actor.cloned(),
        Target::Npc { owner: Some(actor), .. } if original(actor) => Some(actor.clone()),
        target @ Target::Npc { .. } => Some(target.group()),
    }
}

/// A text macro that the step removed, because it has no value: how the lines write it, the number of lines
/// (info IDs) where mwpipe removed it at least once, and one line as an example.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RemovedMacro {
    pub written: String,
    pub lines: usize,
    pub example: String,
    /// True if `skip_macros` lists the macro: mwpipe makes no file for these texts.
    pub skipped: bool,
}

/// Lower-case macro name (without `%`) -> its use.
pub type RemovedMacros = BTreeMap<String, RemovedMacro>;

/// The NPC that says the line of a target, if it is only one: the actor of the line, or of an actor directory.
pub(super) fn speaker<'a>(info: &Info, directory: &[String], order: &'a LoadOrder) -> Option<&'a Npc> {
    order.npcs.get(&info.actor).or_else(|| match Target::of(directory)? {
        Target::Npc { owner, .. } => order.npcs.get(owner?),
        Target::Creature(_) => None,
    })
}

/// The macros that the speaker of a target gives: one NPC (a line for one actor, or an actor directory), or else
/// the race of the directory and the conditions of the line. The values are the display names of the game.
///
/// With `player_ranks`, `%PCRank` and the next rank come from the faction of the speaker and the rank directory
/// of the player. A file without a rank directory is for a player who is not a member: OpenMW then gives the name
/// of the first rank for both.
fn speaker_macros(
    info: &Info,
    directory: &[String],
    speaker: Option<&Npc>,
    names: &Names,
    player_ranks: bool,
) -> BTreeMap<String, String> {
    let condition = |value: &str| Some(value.to_string()).filter(|v| !v.is_empty() && v != "ffff");
    let (race, class, faction) = match speaker {
        Some(npc) => (condition(&npc.race), condition(&npc.class), condition(&npc.faction)),
        None => {
            let (race, owner) = match Target::of(directory) {
                Some(Target::Npc { race, owner, .. }) => (race, owner),
                _ => (&info.race, None),
            };
            let (race, faction) = match owner.filter(|owner| names.factions.contains_key(*owner)) {
                Some(faction) => (condition(race), condition(faction)), // a faction directory (VoV row 5)
                None => (condition(race), condition(&info.faction)),
            };
            (race, condition(&info.class), faction)
        }
    };
    let mut values = BTreeMap::new();
    let mut put = |key: &str, value: Option<&String>| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            values.insert(key.to_string(), value.clone());
        }
    };
    put("name", speaker.map(|n| &n.name));
    put("race", race.and_then(|r| names.races.get(&r)));
    put("class", class.and_then(|c| names.classes.get(&c)));
    put("faction", faction.as_ref().and_then(|f| names.factions.get(f)));
    let rank = speaker.and_then(|n| n.rank).zip(faction.as_ref());
    put("rank", rank.and_then(|(rank, f)| names.ranks.get(f).and_then(|r| r.get(rank as usize))));
    if player_ranks && let Some(ranks) = faction.as_ref().and_then(|f| names.ranks.get(f)) {
        // the rank directory of the player: <faction>/<rank from 1> at the end
        let member = match directory {
            [.., f, number] if names.factions.contains_key(f) => number.parse::<usize>().ok().filter(|n| *n >= 1),
            _ => None,
        };
        let (rank, next) = match member {
            Some(number) => (number - 1, number.min(9)),
            None => (0, 0),
        };
        put("pcrank", ranks.get(rank));
        put("pcnextrank", ranks.get(next));
        put("nextpcrank", ranks.get(next));
    }
    values
}

/// A missing voice -> the targets that need it.
pub type Missing = BTreeMap<String, Vec<String>>;
/// A race and sex (or "creature") -> the number of targets that the voice `skip` removes.
pub type Skipped = BTreeMap<String, usize>;

/// The cloned voice of a reference name.
#[derive(Debug, Clone, PartialEq)]
pub struct ClonedVoice {
    /// The name of the voice in the references. The copies of a character have the voice of the first ID
    /// (`cloning::merge_copies`).
    pub name: String,
    /// The hash of the reference clip.
    pub hash: String,
}

/// A reference name (an actor ID, or "race/sex") -> its voice.
pub type ClonedVoices = HashMap<String, ClonedVoice>;

/// The result of `make_jobs`.
#[derive(Debug, Default)]
pub struct PlanJobs {
    pub jobs: IndexMap<Dir, Job>,
    /// The voices that are missing: no entry in voices.toml, or `original` without voice files in the game.
    pub missing: Missing,
    /// The targets that the voice `skip` removes.
    pub skipped: Skipped,
    /// The text macros that have no value.
    pub removed: RemovedMacros,
}

/// The speakers in `[pronunciation]` that no file has, for example because of a spelling error, or because the actor
/// has no files of its own.
pub fn unused_dictionaries<'a>(cfg: &'a VoiceConfig, jobs: &IndexMap<Dir, Job>) -> Vec<&'a str> {
    let used: HashSet<&str> =
        jobs.keys().flat_map(|path| cfg.pronunciation.speakers_of(&path[..path.len() - 1])).collect();
    cfg.pronunciation.speakers().filter(|speaker| !used.contains(speaker)).collect()
}

/// The jobs of a plan: a job for each target, if it has a voice and a text.
///
/// A job with a cloned voice has the voice `original:<name>` (the name of the voice in `references`), and its
/// cache key uses the hash of the clip. Thus the copies of a character share their texts.
pub fn make_jobs(plan: &Plan, order: &LoadOrder, cfg: &VoiceConfig, references: &ClonedVoices) -> PlanJobs {
    let PlanJobs { mut jobs, mut missing, mut skipped, mut removed } = PlanJobs::default();
    let mut speller = Speller::new(&cfg.pronunciation);
    let mut texts: HashMap<(String, BTreeMap<String, String>), String> = HashMap::new();
    let mut counted: HashSet<(String, String)> = HashSet::new(); // (macro, info ID)
    for (target, info) in &plan.targets {
        let directory = &target[..target.len() - 1];
        let missing_name = || Target::of(directory).map_or_else(|| directory.join("/"), |target| target.group());
        let Some(voice) = cfg.voice_for(directory) else {
            missing.entry(missing_name()).or_default().push(target.join("/"));
            continue;
        };
        if voice == SKIP {
            *skipped.entry(missing_name()).or_default() += 1;
            continue;
        }
        let (voice, key_voice) = if voice == ORIGINAL {
            let name = reference_name(directory, cfg);
            match name.as_ref().and_then(|n| references.get(n)) {
                Some(ClonedVoice { name, hash }) => (format!("{ORIGINAL}:{name}"), format!("reference:{hash}")),
                None => {
                    let name = name.unwrap_or_else(missing_name);
                    missing.entry(format!("{name} ({ORIGINAL})")).or_default().push(target.join("/"));
                    continue;
                }
            }
        } else {
            (voice.clone(), voice.clone())
        };
        let values =
            speaker_macros(info, directory, speaker(info, directory, order), &order.names, cfg.lines.player_ranks);
        let text = texts.entry((info.id.clone(), values)).or_insert_with_key(|(_, values)| {
            let prepared = text::prepare_text(&info.text, values, &cfg.macros);
            let mut skip = false;
            for written in prepared.removed {
                let key = written.trim_start_matches('%').to_lowercase();
                let skipped = cfg.lines.skip_macros.listed(&key);
                skip |= skipped;
                let entry = removed.entry(key.clone()).or_insert_with(|| RemovedMacro {
                    written: written.clone(),
                    lines: 0,
                    example: info.text.clone(),
                    skipped,
                });
                if counted.insert((key, info.id.clone())) {
                    entry.lines += 1; // count each line once, for all its texts
                }
            }
            if skip { String::new() } else { prepared.text }
        });
        if text.is_empty() {
            continue;
        }
        // the dictionary depends on the speaker: apply it for each job, last before the key
        let text = speller.apply(directory, text);
        let key = cache_key(cfg, &key_voice, &text);
        let source = info.source.clone();
        jobs.insert(target.clone(), Job { path: target.clone(), voice, text, key, source });
    }
    PlanJobs { jobs, missing, skipped, removed }
}

/// The counts of the voices step (`voices.counts` in the JSON of `--json`).
#[derive(Debug, Serialize)]
pub struct Counts<'a> {
    pub lines: LineCounts,
    /// The files and characters for each voice, sorted by the voice.
    pub voices: Vec<VoiceCount<'a>>,
    /// The files, texts and characters for each source (the plugin that adds the line first), in the order of
    /// the files. One text can be the audio of many files.
    pub sources: Vec<SourceCount<'a>>,
    pub files: usize,
    pub texts: usize,
    /// The characters of all files: a text with many files counts many times.
    pub characters: usize,
    /// The characters of all texts: each text counts one time.
    pub text_characters: usize,
}

/// The counts of the plan.
#[derive(Debug, Serialize)]
pub struct LineCounts {
    /// The lines that VoV can play.
    pub lines: usize,
    /// The lines that mods changed.
    pub changed: usize,
    /// The lines with no speaker that mwpipe can find.
    pub no_speaker: usize,
    /// The lines only for actors that are not in the game world or not in the cell of the line.
    pub elsewhere: usize,
    /// The lines skipped for text macros (`skip_macros`).
    pub macros_skipped: usize,
    /// The lines skipped for an empty text in `[overrides]`.
    pub overrides_skipped: usize,
    /// The files for a rank of the player (`player_ranks`).
    pub rank_files: usize,
}

#[derive(Debug, Serialize)]
pub struct VoiceCount<'a> {
    pub voice: &'a str,
    pub files: usize,
    pub characters: usize,
}

#[derive(Debug, Serialize)]
pub struct SourceCount<'a> {
    pub source: &'a str,
    pub files: usize,
    pub texts: usize,
    pub characters: usize,
}

/// Calculate the counts of the plan and of the files.
pub fn counts<'a>(plan: &Plan, jobs: &'a IndexMap<Dir, Job>) -> Counts<'a> {
    let mut by_voice: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    let mut texts: IndexMap<&str, &Job> = IndexMap::new();
    let mut files: HashMap<&str, usize> = HashMap::new();
    for job in jobs.values() {
        let entry = by_voice.entry(&job.voice).or_default();
        entry.0 += 1;
        entry.1 += job.text.chars().count();
        texts.entry(job.key.as_str()).or_insert(job);
        *files.entry(job.source.as_str()).or_default() += 1;
    }
    let (total, sources) = by_source(texts.into_values());
    let rank_files = if plan.rank_files > 0 { jobs.keys().filter(|path| is_rank_file(path)).count() } else { 0 };
    Counts {
        lines: LineCounts {
            lines: plan.lines,
            changed: plan.changed.len(),
            no_speaker: plan.no_speaker,
            elsewhere: plan.elsewhere,
            macros_skipped: plan.macros_skipped,
            overrides_skipped: plan.overrides_skipped,
            rank_files,
        },
        voices: by_voice
            .into_iter()
            .map(|(voice, (files, characters))| VoiceCount { voice, files, characters })
            .collect(),
        sources: sources
            .into_iter()
            .map(|(source, count)| SourceCount {
                source,
                files: files.get(source).copied().unwrap_or_default(),
                texts: count.texts,
                characters: count.chars,
            })
            .collect(),
        files: jobs.len(),
        texts: total.texts,
        characters: jobs.values().map(|job| job.text.chars().count()).sum(),
        text_characters: total.chars,
    }
}

/// The counts as tables: the lines of the plan, the files for each voice, and the texts for each source.
fn counts_text(counts: &Counts) -> String {
    let c = &counts.lines;
    let mut lines = Table::new(&[("lines", Align::Left), ("count", Align::Right)]);
    lines.row(["VoV can play".to_string(), c.lines.to_string()]);
    lines.row(["changed by mods".to_string(), c.changed.to_string()]);
    lines.row(["no speaker that mwpipe can find".to_string(), c.no_speaker.to_string()]);
    lines.row(["only for actors not in the game world or not in the cell".to_string(), c.elsewhere.to_string()]);
    lines.row(["skipped for text macros".to_string(), c.macros_skipped.to_string()]);
    lines.row(["skipped for an empty override".to_string(), c.overrides_skipped.to_string()]);
    let mut voices = Table::new(&[("voice", Align::Left), ("files", Align::Right), ("characters", Align::Right)]);
    for v in &counts.voices {
        voices.row([v.voice.to_string(), v.files.to_string(), v.characters.to_string()]);
    }
    voices.row(["(all voices)".to_string(), counts.files.to_string(), counts.characters.to_string()]);
    let mut sources = Table::new(&[
        ("source", Align::Left),
        ("files", Align::Right),
        ("texts", Align::Right),
        ("characters", Align::Right),
    ]);
    for s in &counts.sources {
        sources.row([s.source.to_string(), s.files.to_string(), s.texts.to_string(), s.characters.to_string()]);
    }
    sources.row([
        ALL_SOURCES.to_string(),
        counts.files.to_string(),
        counts.texts.to_string(),
        counts.text_characters.to_string(),
    ]);
    format!("{}\n{}\n{}", lines.render(), voices.render(), sources.render())
}

/// Report the counts of the plan, the files and characters for each voice, and the texts for each source.
pub fn report(reports: &mut Reports, plan: &Plan, jobs: &IndexMap<Dir, Job>) {
    let counts = counts(plan, jobs);
    reports.write(
        "voices.counts",
        "voices: the lines, the files for each voice and the texts for each source",
        &counts,
        || counts_text(&counts),
    );
    if counts.lines.rank_files > 0 {
        log::info!(
            "voices: {} of these files are for a rank of the player (%PCRank, %NextPCRank). To stop them, set \
             player_ranks = false in [lines]",
            counts.lines.rank_files
        );
    }
}

/// With `--show-modifications`: report each line whose text a mod changed, with the old text and the new text. The counts
/// give the number of these lines.
pub fn report_changed(reports: &mut Reports, plan: &Plan) {
    if !reports.modifications() || plan.changed.is_empty() {
        return;
    }
    let title = "voices: the lines whose text a mod changed. The step makes them again";
    reports.write("voices.changed", title, &plan.changed, || {
        let mut table = Table::new(&[
            ("info ID", Align::Left),
            ("source", Align::Left),
            ("old text", Align::Left),
            ("new text", Align::Left),
        ]);
        for line in &plan.changed {
            table.row([&line.id, &line.source, &line.old, &line.new]);
        }
        table.render()
    });
}

/// Report the text macros that the step removed, so that the user can give them a value in `[macros]`.
pub fn report_macros(reports: &mut Reports, removed: &RemovedMacros) {
    if removed.is_empty() {
        return;
    }
    let title = format!(
        "voices: these text macros have no value, thus mwpipe removes them. To give a value, add them to [macros] \
         in voices.toml, for example \"{}\" = \"...\"",
        removed.values().next().map(|m| m.written.as_str()).unwrap_or_default()
    );
    let list: Vec<&RemovedMacro> = removed.values().collect();
    reports.write("voices.macros", &title, &list, || {
        let mut table = Table::new(&[
            ("macro", Align::Left),
            ("lines", Align::Right),
            ("skipped", Align::Left),
            ("example", Align::Left),
        ]);
        for m in &list {
            let skipped = if m.skipped { "yes (skip_macros)" } else { "no" };
            table.row([m.written.clone(), m.lines.to_string(), skipped.to_string(), m.example.clone()]);
        }
        table.render()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voices::VoiceIndex;
    use crate::voices::plan::ChangedLine;
    use crate::voices::plan::plan;
    use crate::voices::records::Sex;
    use crate::voices::test_fixtures::*;
    use rstest::rstest;

    fn cloned(name: &str, hash: &str) -> ClonedVoice {
        ClonedVoice { name: name.into(), hash: hash.into() }
    }

    #[test]
    fn jobs_use_the_voices_and_report_missing_ones() {
        let infos = vec![
            line("1", &[("race", "nord"), ("sex", "m"), ("text", "I am %Name.")]),
            line("2", &[("actor", "mudcrab")]),
            line("3", &[("race", "dark elf"), ("sex", "f")]),
        ];
        let order = order(infos, &["mudcrab"]);
        let cfg = cfg("[voices]\n\"nord/m\" = \"nm\"\n[actors]\na = \"hero\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let PlanJobs { jobs, missing, .. } = make_jobs(&plan, &order, &cfg, &ClonedVoices::new());
        let found: Vec<(String, &str, &str)> =
            jobs.values().map(|j| (j.path.join("/"), j.voice.as_str(), j.text.as_str())).collect();
        assert_eq!(found, [("nord/m/a/1".to_string(), "hero", "I am a.")]);
        let missing: Vec<(&str, usize)> = missing.iter().map(|(k, v)| (k.as_str(), v.len())).collect();
        assert_eq!(missing, [("creature", 1), ("dark elf/f", 1)]);
    }

    #[rstest]
    #[case::race("[voices]\ndefault = \"original\"\nnord = \"skip\"\n", &[("nord/f", 1), ("nord/m", 1)])]
    #[case::race_and_sex("[voices]\ndefault = \"original\"\n\"nord/m\" = \"skip\"\n", &[("nord/m", 1)])]
    #[case::creature("[voices]\ndefault = \"original\"\ncreature = \"skip\"\nnord = \"skip\"\n", &[("creature", 1), ("nord/f", 1), ("nord/m", 1)])]
    fn skip_makes_no_files_and_needs_no_voice(#[case] voices: &str, #[case] expected: &[(&str, usize)]) {
        let infos = vec![line("1", &[("race", "nord")]), line("2", &[("actor", "mudcrab")])];
        let order = order(infos, &["mudcrab"]);
        let cfg = cfg(voices);
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let PlanJobs { jobs, missing, skipped, .. } = make_jobs(&plan, &order, &cfg, &ClonedVoices::new());
        let expected: BTreeMap<String, usize> = expected.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        assert_eq!(skipped, expected);
        assert!(jobs.keys().all(|path| !path[0].starts_with("nord") || !expected.contains_key(&path[..2].join("/"))));
        // the voices that are left are "original" without references: missing, but never a skipped one
        assert!(missing.keys().all(|name| !expected.keys().any(|k| name.starts_with(k.as_str()))), "{missing:?}");
    }

    #[test]
    fn original_voices_use_the_references() {
        let infos = vec![
            line("1", &[("race", "nord"), ("sex", "m")]),
            line("2", &[("race", "dark elf"), ("sex", "m")]),
            line("3", &[("actor", "mudcrab")]),
        ];
        let order = order(infos, &["mudcrab"]);
        let cfg = cfg("[voices]\ndefault = \"original\"\ncreature = \"original\"\n[actors]\na = \"original\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let entry = |name: &str, voice: &str, hash: &str| (name.to_string(), cloned(voice, hash));
        let references = HashMap::from([entry("a", "a", "h1"), entry("dark elf/m", "dark elf/m", "h2")]);
        let PlanJobs { jobs, missing, .. } = make_jobs(&plan, &order, &cfg, &references);
        let found: Vec<(String, &str)> = jobs.values().map(|j| (j.path.join("/"), j.voice.as_str())).collect();
        assert_eq!(
            found,
            [("nord/m/a/1".to_string(), "original:a"), ("dark elf/m/2".to_string(), "original:dark elf/m")]
        );
        assert_eq!(jobs[0].key, cache_key(&cfg, "reference:h1", "Hello."));
        let missing: Vec<&str> = missing.keys().map(String::as_str).collect();
        assert_eq!(missing, ["mudcrab (original)"]);
    }

    /// The jobs of three lines with a cloned voice (dark elf/m) and a voice of the server (NM for nord/m), as path, text, key.
    fn jobs_with(settings: &str) -> (Vec<(String, String, String)>, Vec<String>) {
        let infos = vec![
            line("1", &[("race", "nord"), ("sex", "m"), ("text", "Hail %God.")]),
            line("2", &[("race", "nord"), ("sex", "m")]),
            line("3", &[("race", "dark elf"), ("sex", "m"), ("text", "Hail Vivec.")]),
        ];
        let order = order(infos, &[]);
        let cfg = cfg(&format!(
            "[voices]\n\"nord/m\" = \"NM\"\n\"dark elf/m\" = \"original\"\n[macros]\n\"%God\" = \"Vivec\"\n{settings}"
        ));
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let references = HashMap::from([("dark elf/m".to_string(), cloned("dark elf/m", "h"))]);
        let jobs = make_jobs(&plan, &order, &cfg, &references).jobs;
        let mut found: Vec<_> = jobs.values().map(|j| (j.path.join("/"), j.text.clone(), j.key.clone())).collect();
        found.sort();
        (found, unused_dictionaries(&cfg, &jobs).into_iter().map(String::from).collect())
    }

    #[rstest]
    #[case::global("[pronunciation.global]\nvivec = \"Vivvek\"\n", ["Hail Vivvek.", "Hail Vivvek.", "Hello."], &[])]
    #[case::cmu_symbols_are_no_stage_direction("[pronunciation.global]\nvivec = \"[V IH1 V EH0 K]\"\n", ["Hail [V IH1 V EH0 K].", "Hail [V IH1 V EH0 K].", "Hello."], &[])]
    #[case::speaker_of_a_cloned_voice("[pronunciation.\"Dark Elf/m\"]\nvivec = \"Vivvek\"\n", ["Hail Vivvek.", "Hail Vivec.", "Hello."], &[])]
    #[case::speaker_of_a_server_voice("[pronunciation.\"nord/m\"]\nvivec = \"Vivvek\"\n", ["Hail Vivec.", "Hail Vivvek.", "Hello."], &[])]
    #[case::voice_name_is_no_speaker("[pronunciation.nm]\nvivec = \"Vivvek\"\n", ["Hail Vivec.", "Hail Vivec.", "Hello."], &["nm"])]
    fn a_dictionary_changes_only_the_keys_of_the_changed_texts(
        #[case] pronunciation: &str,
        #[case] texts: [&str; 3],
        #[case] unused: &[&str],
    ) {
        let (before, _) = jobs_with("");
        let (after, found_unused) = jobs_with(pronunciation);
        assert_eq!(after.iter().map(|(_, text, _)| text.as_str()).collect::<Vec<_>>(), texts);
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(old.0, new.0);
            assert_eq!(old.1 == new.1, old.2 == new.2, "{old:?} {new:?}");
        }
        assert_eq!(found_unused, unused);
    }

    #[rstest]
    #[case::text("\"Hail Vivec.\" = \"Hi.\"", &["Hail Vivec.", "Hello.", "Hi."])]
    #[case::other_rules_apply("\"Hail Vivec.\" = \"Hail @%God#.\"", &["Hail Vivec.", "Hello.", "Hail Vivec."])]
    #[case::text_of_the_plugin("\"Hail %God.\" = \"Hi.\"", &["Hi.", "Hello.", "Hail Vivec."])]
    #[case::empty("\"Hail Vivec.\" = \"\"", &["Hail Vivec.", "Hello."])]
    fn an_override_changes_only_the_key_of_its_line(#[case] overrides: &str, #[case] texts: &[&str]) {
        // by the info ID: lines 1 and 2 are for nord/m, line 3 for dark elf/m
        let jobs = |settings: &str| {
            let (mut jobs, _) = jobs_with(settings);
            jobs.sort_by_key(|(path, _, _)| path.rsplit('/').next().map(String::from));
            jobs
        };
        let (before, after) = (jobs(""), jobs(&format!("[overrides]\n{overrides}\n")));
        assert_eq!(after.iter().map(|(_, text, _)| text.as_str()).collect::<Vec<_>>(), texts);
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(old.0, new.0);
            assert_eq!(old.1 == new.1, old.2 == new.2, "{old:?} {new:?}");
        }
    }

    #[test]
    fn copies_of_a_character_share_the_voice_and_the_texts() {
        let mut order = order(vec![line("1", &[("race", "nord"), ("sex", "m")])], &[]);
        order.npcs.insert("e".into(), person("e", "nord", Sex::Male, "", "commoner"));
        order.cells.insert("e".into(), HashSet::from(["balmora".to_string()]));
        let cfg = cfg("[actors]\na = \"original\"\ne = \"original\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let hash = || cloned("a", "h1");
        let references = HashMap::from([("a".to_string(), hash()), ("e".to_string(), hash())]);
        let jobs = make_jobs(&plan, &order, &cfg, &references).jobs;
        let mut found: Vec<(String, &str, &str)> =
            jobs.values().map(|j| (j.path.join("/"), j.voice.as_str(), j.key.as_str())).collect();
        found.sort();
        let key = cache_key(&cfg, "reference:h1", "Hello.");
        assert_eq!(
            found,
            [("nord/m/a/1".into(), "original:a", key.as_str()), ("nord/m/e/1".into(), "original:a", &key)]
        );
    }

    #[rstest]
    #[case::race_dir(&["nord", "m"], None, &[], &[("race", "Nord")])]
    #[case::conditions(&["dark elf", "m"], None, &[("faction", "guild"), ("class", "trader")], &[("class", "Trader"), ("faction", "Fighters Guild"), ("race", "Dark Elf")])]
    #[case::no_faction(&["nord", "m"], None, &[("faction", "ffff")], &[("race", "Nord")])]
    #[case::one_npc(&["nord", "f", "b"], Some("b"), &[("class", "trader")], &[("class", "Commoner"), ("faction", "Fighters Guild"), ("name", "b"), ("race", "Nord"), ("rank", "Apprentice")])]
    #[case::creature(&["creature", "mudcrab"], None, &[], &[])]
    fn the_speaker_gives_the_macros(
        #[case] directory: &[&str],
        #[case] actor: Option<&str>,
        #[case] conditions: &[(&str, &str)],
        #[case] expected: &[(&str, &str)],
    ) {
        let mut npc = person("b", "nord", Sex::Female, "guild", "commoner");
        npc.rank = Some(1);
        let directory: Vec<String> = directory.iter().map(|d| d.to_string()).collect();
        let values = speaker_macros(&line("1", conditions), &directory, actor.map(|_| &npc), &names(), false);
        let expected: BTreeMap<String, String> = expected.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(values, expected);
    }

    #[rstest]
    #[case::not_a_member(&["nord", "f", "guild"], None, Some(("Associate", "Associate")))]
    #[case::first_rank(&["nord", "f", "guild", "1"], None, Some(("Associate", "Apprentice")))]
    #[case::last_rank(&["nord", "f", "guild", "2"], None, Some(("Apprentice", "")))]
    #[case::actor_dir(&["nord", "f", "b", "guild", "1"], Some("b"), Some(("Associate", "Apprentice")))]
    #[case::no_faction(&["nord", "f"], None, None)]
    fn the_rank_directory_gives_the_rank_of_the_player(
        #[case] directory: &[&str],
        #[case] actor: Option<&str>,
        #[case] expected: Option<(&str, &str)>,
    ) {
        let npc = person("b", "nord", Sex::Female, "guild", "commoner");
        let directory: Vec<String> = directory.iter().map(|d| d.to_string()).collect();
        let values = speaker_macros(&line("1", &[]), &directory, actor.map(|_| &npc), &names(), true);
        let get = |key: &str| values.get(key).cloned().unwrap_or_default();
        let found = (get("pcrank"), get("nextpcrank"));
        assert_eq!(found.0.is_empty() && found.1.is_empty(), expected.is_none());
        if let Some((rank, next)) = expected {
            assert_eq!(found, (rank.to_string(), next.to_string()));
            assert_eq!(get("pcnextrank"), next);
        }
    }

    #[test]
    fn jobs_fill_the_macros_and_report_the_removed_ones() {
        let infos = vec![
            line("1", &[("faction", "guild"), ("text", "You left the %Faction.")]),
            line("2", &[("race", "nord"), ("sex", "m"), ("text", "A %Race of %Foo and %Foo.")]),
            line("3", &[("race", "dark elf"), ("text", "Hello %Name.")]),
        ];
        let mut order = order(infos, &[]);
        order.names = names();
        let cfg = cfg("[voices]\ndefault = \"n\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let PlanJobs { jobs, removed, .. } = make_jobs(&plan, &order, &cfg, &ClonedVoices::new());
        let mut texts: Vec<(String, &str)> = jobs.values().map(|j| (j.path.join("/"), j.text.as_str())).collect();
        texts.sort();
        assert_eq!(
            texts,
            [
                ("dark elf/f/3".to_string(), "Hello."),
                ("dark elf/m/3".to_string(), "Hello."),
                ("nord/f/1".to_string(), "You left the Fighters Guild."),
                ("nord/m/2".to_string(), "A Nord of and."),
            ]
        );
        let found: Vec<(&str, &str, usize)> =
            removed.iter().map(|(k, m)| (k.as_str(), m.written.as_str(), m.lines)).collect();
        // %Foo twice in one text; the two files of line 3 share one text
        assert_eq!(found, [("foo", "%Foo", 1), ("name", "%Name", 1)]);
        assert_eq!(removed["name"].example, "Hello %Name.");
    }

    #[test]
    fn a_line_without_words_gets_no_file() {
        let nord = |id: &str, text: &str| line(id, &[("race", "nord"), ("sex", "m"), ("text", text)]);
        let order = order(vec![nord("1", "[He nods.]"), nord("2", "[Nods.] Yes.")], &[]);
        let cfg = cfg("[voices]\ndefault = \"n\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let jobs = make_jobs(&plan, &order, &cfg, &ClonedVoices::new()).jobs;
        let found: Vec<(String, &str)> = jobs.values().map(|j| (j.path.join("/"), j.text.as_str())).collect();
        assert_eq!(found, [("nord/m/2".to_string(), "Yes.")]);
    }

    #[rstest]
    #[case::fill_all("", &[("nord/f/guild/1", "You left the Fighters Guild."), ("nord/m/1", "You left the.")])]
    #[case::skip_listed("[lines]\nskip_macros = [\"%Faction\"]\n", &[("nord/f/guild/1", "You left the Fighters Guild.")])]
    fn faction_lines_get_a_file_for_each_faction(#[case] extra: &str, #[case] expected: &[(&str, &str)]) {
        let infos = vec![line("1", &[("race", "nord"), ("text", "You left the %Faction.")])];
        let mut order = order(infos, &[]);
        order.names = names();
        let cfg = cfg(&format!("[voices]\ndefault = \"n\"\n{extra}"));
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        assert_eq!(targets(&plan), ["nord/f/guild/1", "nord/m/1"]);
        let PlanJobs { jobs, removed, .. } = make_jobs(&plan, &order, &cfg, &ClonedVoices::new());
        let mut texts: Vec<(String, &str)> = jobs.values().map(|j| (j.path.join("/"), j.text.as_str())).collect();
        texts.sort();
        let expected: Vec<(String, &str)> = expected.iter().map(|(p, t)| (p.to_string(), *t)).collect();
        assert_eq!(texts, expected);
        assert_eq!(removed["faction"].skipped, !extra.is_empty());
    }

    #[rstest]
    #[case::race(&["nord", "m"], "", Some("nord/m"))]
    #[case::actor(&["nord", "m", "a"], "a = \"original\"", Some("a"))]
    #[case::actor_with_named_voice(&["nord", "m", "a"], "a = \"hero\"", Some("nord/m"))]
    #[case::faction(&["nord", "m", "hlaalu"], "", Some("nord/m"))]
    #[case::creature(&["creature", "mudcrab"], "", Some("mudcrab"))]
    #[case::any_creature(&["creature"], "", None)]
    fn reference_names(#[case] directory: &[&str], #[case] actors: &str, #[case] expected: Option<&str>) {
        let directory: Vec<String> = directory.iter().map(|d| d.to_string()).collect();
        let cfg = cfg(&format!("[actors]\n{actors}\n"));
        assert_eq!(reference_name(&directory, &cfg).as_deref(), expected);
    }

    #[test]
    fn the_counts_align_the_columns_and_have_the_totals() {
        let job = |dir: &str, voice: &str, text: &str, source: &str| {
            let path: Dir = vec![dir.into()];
            (
                path.clone(),
                Job { path, voice: voice.into(), text: text.into(), key: text.into(), source: source.into() },
            )
        };
        let jobs: IndexMap<Dir, Job> = [
            job("a", "en_male_01", "abc", "Morrowind.esm"),
            job("b", "a_very_long_name_of_a_voice", "abc", "Morrowind.esm"),
            job("c", "en_male_01", "de", "A_very_long_name_of_a_plugin.esp"),
        ]
        .into_iter()
        .collect();
        let changed = ChangedLine { id: "1".into(), source: "Mod.esp".into(), old: "a".into(), new: "b".into() };
        let plan = Plan { lines: 3, changed: vec![changed], ..Plan::default() };
        let counts = counts(&plan, &jobs);
        assert_eq!((counts.files, counts.texts, counts.characters, counts.text_characters), (3, 2, 8, 5));
        let text = counts_text(&counts);
        let tables: Vec<&str> = text.split("\n\n").collect();
        assert!(tables[0].starts_with("lines  "), "{text}");
        assert!(tables[0].contains("\nVoV can play  ") && tables[0].contains("\nchanged by mods  "), "{text}");
        assert_eq!(
            tables[1],
            "voice                        files  characters\n\
             a_very_long_name_of_a_voice      1           3\n\
             en_male_01                       2           5\n\
             (all voices)                     3           8"
        );
        assert_eq!(
            tables[2],
            "source                            files  texts  characters\n\
             Morrowind.esm                         2      1           3\n\
             A_very_long_name_of_a_plugin.esp      1      1           2\n\
             (all sources)                         3      2           5\n"
        );
    }
}
