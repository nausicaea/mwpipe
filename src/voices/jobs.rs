//! The jobs of the voices step: the voice, the text and the cache key of each file in the plan.

use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;

use super::config::{ORIGINAL, SKIP, VoiceConfig};
use super::estimate::by_source;
use super::generate::{Job, cache_key};
use super::records::{Info, LoadOrder, Names, Npc};
use super::{Dir, Plan, cloning, text};

/// Return true if the target is in a rank directory of the player: `.../<faction>/<rank>/<info>`.
fn is_rank_file(target: &[String]) -> bool {
    target.len() >= 5 && target[target.len() - 2].parse::<u8>().is_ok()
}

/// The reference of a target directory with the voice `original`: the actor of an actor directory (if voices.toml
/// gives it `original`), the creature, or the race and sex.
fn reference_name(directory: &[String], cfg: &VoiceConfig) -> Option<String> {
    let original = |actor: &String| cfg.actors.get(actor).is_some_and(|v| v == ORIGINAL);
    match directory {
        [first, actor, ..] if first == "creature" => Some(actor.clone()),
        [_, _, actor, ..] if original(actor) => Some(actor.clone()),
        [race, sex, ..] if race != "creature" => Some(cloning::group_name(race, sex)),
        _ => None,
    }
}

/// A text macro that the step removed, because it has no value: how the lines write it, the number of lines
/// (info IDs) where mwpipe removed it at least once, and one line as an example.
#[derive(Debug, Clone, PartialEq)]
pub struct RemovedMacro {
    pub written: String,
    pub lines: usize,
    pub example: String,
    /// True if `skip_macros` lists the macro: mwpipe makes no file for these texts.
    pub skipped: bool,
}

/// Lower-case macro name (without `%`) -> its use.
pub type RemovedMacros = BTreeMap<String, RemovedMacro>;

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
            let race = match directory {
                [race, _, ..] if race != "creature" => condition(race),
                _ => condition(&info.race),
            };
            let faction = match directory {
                [race, _, faction, ..] if race != "creature" && names.factions.contains_key(faction) => {
                    condition(faction) // a faction directory (VoV row 5)
                }
                _ => condition(&info.faction),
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

/// A reference name (an actor ID, or "race/sex") -> the name of its voice and the hash of its clip. The copies of a
/// character have the voice of the first ID (`cloning::merge_copies`).
pub type ReferenceHashes = HashMap<String, (String, String)>;

/// The jobs of a plan: a job for each target. Also return the voices that are missing, with the targets that
/// need them: no entry in voices.toml, or `original` without voice files in the game. Also return the number of
/// targets that the voice `skip` removes, for each race and sex (or "creature").
///
/// A job with a cloned voice has the voice `original:<name>` (the name of the voice in `references`), and its
/// cache key uses the hash of the clip. Thus the copies of a character share their texts.
pub fn make_jobs(
    plan: &Plan,
    order: &LoadOrder,
    cfg: &VoiceConfig,
    references: &ReferenceHashes,
) -> (IndexMap<Dir, Job>, Missing, Skipped, RemovedMacros) {
    let mut jobs = IndexMap::new();
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut missing: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut removed = RemovedMacros::new();
    let mut texts: HashMap<(String, BTreeMap<String, String>), String> = HashMap::new();
    let mut counted: HashSet<(String, String)> = HashSet::new(); // (macro, info ID)
    for (target, info) in &plan.targets {
        let directory = &target[..target.len() - 1];
        let missing_name =
            || if directory[0] == "creature" { "creature".to_string() } else { directory[..2].join("/") };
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
                Some((name, hash)) => (format!("{ORIGINAL}:{name}"), format!("reference:{hash}")),
                None => {
                    let name = name.unwrap_or_else(missing_name);
                    missing.entry(format!("{name} ({ORIGINAL})")).or_default().push(target.join("/"));
                    continue;
                }
            }
        } else {
            (voice.clone(), voice.clone())
        };
        let speaker = order.npcs.get(&info.actor).or_else(|| match directory {
            [first, _, actor, ..] if first != "creature" => order.npcs.get(actor),
            _ => None,
        });
        let values = speaker_macros(info, directory, speaker, &order.names, cfg.lines.player_ranks);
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
        let key = cache_key(cfg, &key_voice, text);
        let source = info.source.clone();
        jobs.insert(target.clone(), Job { path: target.clone(), voice, text: text.clone(), key, source });
    }
    (jobs, missing, skipped, removed)
}

/// Log the files, texts and characters for each source: the plugin that adds the line first. One text can be
/// the audio of many files; the characters are the characters of the texts.
fn report_sources(jobs: &IndexMap<Dir, Job>) {
    let mut texts: IndexMap<&str, &Job> = IndexMap::new();
    let mut files: HashMap<&str, usize> = HashMap::new();
    for job in jobs.values() {
        texts.entry(job.key.as_str()).or_insert(job);
        *files.entry(job.source.as_str()).or_default() += 1;
    }
    let (total, sources) = by_source(texts.into_values());
    log::info!(
        "voices: {} texts ({} characters) for these files. For each source (the plugin that adds the line first):",
        total.texts,
        total.chars
    );
    for (source, count) in &sources {
        let files = files.get(source).copied().unwrap_or_default();
        log::info!("voices:   {source:<28} {files:>6} files {:>6} texts {:>9} characters", count.texts, count.chars);
    }
}

/// Log the text macros that the step removed, so that the user can give them a value in `[macros]`.
pub fn report_macros(removed: &RemovedMacros) {
    if removed.is_empty() {
        return;
    }
    log::info!(
        "voices: these text macros have no value, thus mwpipe removes them. To give a value, add them to [macros] \
         in voices.toml, for example \"{}\" = \"...\":",
        removed.values().next().map(|m| m.written.as_str()).unwrap_or_default()
    );
    for m in removed.values() {
        let skipped = if m.skipped { " (skipped, see skip_macros)" } else { "" };
        log::info!("voices:   {:<14} {:>6} lines{skipped}, for example: {}", m.written, m.lines, m.example);
    }
}

/// Log the counts of the plan, and the files and characters for each voice.
pub fn report(plan: &Plan, jobs: &IndexMap<Dir, Job>) {
    let mut by_voice: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for job in jobs.values() {
        let entry = by_voice.entry(&job.voice).or_default();
        entry.0 += 1;
        entry.1 += job.text.chars().count();
    }
    let macros = if plan.macros_skipped > 0 {
        format!(", {} skipped for text macros", plan.macros_skipped)
    } else {
        String::new()
    };
    log::info!(
        "voices: {} lines that VoV can play, {} changed by mods, {} with no speaker that mwpipe can find, {} only \
         for actors that are not in the game world or not in the cell of the line{macros}",
        plan.lines,
        plan.changed,
        plan.no_speaker,
        plan.elsewhere
    );
    for (voice, (files, chars)) in &by_voice {
        log::info!("voices:   {voice:<24} {files:>6} files {chars:>9} characters");
    }
    let total: usize = by_voice.values().map(|(_, c)| c).sum();
    log::info!("voices: {} files, {total} characters in total", jobs.len());
    report_sources(jobs);
    if plan.rank_files > 0 {
        let ranks = jobs.keys().filter(|path| is_rank_file(path)).count();
        log::info!(
            "voices: {ranks} of these files are for a rank of the player (%PCRank, %NextPCRank). To stop them, set \
             player_ranks = false in [lines]"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voices::VoiceIndex;
    use crate::voices::plan::plan;
    use crate::voices::records::Sex;
    use crate::voices::test_fixtures::*;
    use rstest::rstest;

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
        let (jobs, missing, _, _) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
        let (jobs, missing, skipped, _) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
        let entry = |name: &str, voice: &str, hash: &str| (name.to_string(), (voice.to_string(), hash.to_string()));
        let references = HashMap::from([entry("a", "a", "h1"), entry("dark elf/m", "dark elf/m", "h2")]);
        let (jobs, missing, _, _) = make_jobs(&plan, &order, &cfg, &references);
        let found: Vec<(String, &str)> = jobs.values().map(|j| (j.path.join("/"), j.voice.as_str())).collect();
        assert_eq!(
            found,
            [("nord/m/a/1".to_string(), "original:a"), ("dark elf/m/2".to_string(), "original:dark elf/m")]
        );
        assert_eq!(jobs[0].key, cache_key(&cfg, "reference:h1", "Hello."));
        let missing: Vec<&str> = missing.keys().map(String::as_str).collect();
        assert_eq!(missing, ["mudcrab (original)"]);
    }

    #[test]
    fn copies_of_a_character_share_the_voice_and_the_texts() {
        let mut order = order(vec![line("1", &[("race", "nord"), ("sex", "m")])], &[]);
        order.npcs.insert("e".into(), person("e", "nord", Sex::Male, "", "commoner"));
        order.cells.insert("e".into(), HashSet::from(["balmora".to_string()]));
        let cfg = cfg("[actors]\na = \"original\"\ne = \"original\"\n");
        let plan = plan(&order, &VoiceIndex::new(), &cfg, &HashMap::new());
        let hash = || ("a".to_string(), "h1".to_string());
        let references = HashMap::from([("a".to_string(), hash()), ("e".to_string(), hash())]);
        let (jobs, _, _, _) = make_jobs(&plan, &order, &cfg, &references);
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
        let (jobs, _, _, removed) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
        let (jobs, _, _, removed) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
}
