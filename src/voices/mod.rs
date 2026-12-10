//! The voices step: generate Voices of Vvardenfell (VoV) files for the dialogue lines that have none.
//!
//! See docs/design/voices.md. In short:
//!
//! 1. Read the dialogue lines, NPCs and creatures of the load order (`records`).
//! 2. For each line, find the speakers, and find the file that VoV plays for each speaker (its lookup order).
//! 3. Make a file for each speaker group that has no file, and again for each line whose text a mod changed.
//! 4. Put the files in their own data directory, which has the highest priority. Each run calculates the
//!    complete set of files again, so it removes the files that a voice pack now supplies.
//!
//! The TTS service is a server with the OpenAI-compatible endpoint `POST /v1/audio/speech` (`generate`).

pub mod audio;
pub mod cloning;
pub mod config;
pub mod generate;
pub mod records;
pub mod text;
pub mod transfer;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::util::{Result, file_name, game_path, resolve_ci, sorted_dir, walk_files};

use config::{ORIGINAL, VoiceConfig};
use generate::{Job, cache_key};
use records::{Info, Kind, LoadOrder, Names, Npc, Sex, read_load_order};

/// A directory below Sound/Vo/AIV, as lower-case parts. A target adds the info ID as the last part.
pub type Dir = Vec<String>;
/// Info ID -> the directories that have a file for the line.
pub type VoiceIndex = HashMap<String, HashSet<Dir>>;

const AIV: [&str; 3] = ["sound", "vo", "aiv"];
/// The Lua script of VoV for OpenMW. The step stops if no data directory has it.
pub const VOV_SCRIPT: &str = "scripts/AIVoices/player.lua";
/// The content file of VoV.
pub const VOV_CONTENT: &str = "Voices of Vvardenfell.omwscripts";
const PFP_PLUGIN: &str = "patch for purists.esm";
const BASE_MASTERS: [&str; 3] = ["morrowind.esm", "tribunal.esm", "bloodmoon.esm"];

fn dir(parts: &[&str]) -> Dir {
    parts.iter().map(|p| p.to_string()).collect()
}

// -- the files that exist ----------------------------------------------------------------------------------

/// Add a path (relative to a data directory or in a BSA) to the index if it is a VoV file.
fn add_to_index(index: &mut VoiceIndex, rel: &str) {
    let rel = game_path(rel);
    let parts: Vec<&str> = rel.split('/').collect();
    let Some(file) = parts.last().and_then(|f| f.strip_suffix(".mp3")) else { return };
    if parts.len() > 4 && parts[..3] == AIV {
        index.entry(file.to_string()).or_default().insert(dir(&parts[3..parts.len() - 1]));
    }
}

/// All directories below `root` whose path is `parts` if you ignore the case. OpenMW merges them.
fn dirs_ci(root: &Path, parts: &[&str]) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = if root.is_dir() { vec![root.to_path_buf()] } else { Vec::new() };
    for part in parts {
        found = found
            .iter()
            .flat_map(|d| sorted_dir(d))
            .filter(|c| c.is_dir() && file_name(c).to_lowercase() == *part)
            .collect();
    }
    found
}

/// The VoV files in the loose files of the data directories and in the BSAs.
pub fn voice_index(data_dirs: &[PathBuf], archives: &[PathBuf]) -> VoiceIndex {
    let mut index = VoiceIndex::new();
    for root in data_dirs {
        for base in dirs_ci(root, &AIV) {
            for file in walk_files(&base) {
                if let Ok(rel) = file.strip_prefix(root) {
                    add_to_index(&mut index, &rel.to_string_lossy());
                }
            }
        }
    }
    for archive in archives {
        for name in crate::bsa::names(archive) {
            add_to_index(&mut index, &name);
        }
    }
    index
}

/// Return true if VoV finds a file for this speaker (its lookup order, without the paths with the player rank).
pub fn covered(paths: &HashSet<Dir>, race: &str, sex: &str, actor: &str, faction: &str) -> bool {
    if paths.is_empty() {
        return false;
    }
    for prefix in [vec![race, sex], vec!["creature"]] {
        let with = |rest: &[&str]| dir(&[prefix.as_slice(), rest].concat());
        let mut candidates = vec![with(&[actor]), with(&[])];
        if !faction.is_empty() {
            candidates.extend([with(&[actor, faction]), with(&[faction])]);
        }
        if candidates.iter().any(|c| paths.contains(c)) {
            return true;
        }
    }
    false
}

/// The data directory of VoV: the first one that has its Lua script.
pub fn find_vov(data_dirs: &[PathBuf]) -> Option<PathBuf> {
    data_dirs.iter().find(|root| resolve_ci(root, VOV_SCRIPT).is_some_and(|p| p.is_file())).cloned()
}

/// The text of each line in the base game, and in Patch for Purists if it is in `content`.
/// `plugins` maps the lower-case plugin names to their files.
pub fn base_texts(plugins: &IndexMap<String, PathBuf>, content: &[String]) -> Result<HashMap<String, String>> {
    let mut names: Vec<&str> = BASE_MASTERS.to_vec();
    if content.iter().any(|c| c.to_lowercase() == PFP_PLUGIN) {
        names.push(PFP_PLUGIN);
    }
    let paths: Vec<PathBuf> = names.iter().filter_map(|n| plugins.get(*n).cloned()).collect();
    Ok(read_load_order(&paths)?.infos.into_iter().map(|(id, info)| (id, info.text)).collect())
}

// -- the plan ----------------------------------------------------------------------------------------------

/// The files to make, and the counts for the report.
#[derive(Debug, Default)]
pub struct Plan {
    /// Target (directory and info ID) -> line.
    pub targets: IndexMap<Dir, Info>,
    /// The lines that VoV can play.
    pub lines: usize,
    /// The lines for which the step found no speaker.
    pub no_speaker: usize,
    /// The lines whose speakers are never in the game world, or never in the cell of the line.
    pub elsewhere: usize,
    /// The lines whose text is different from the base game.
    pub changed: usize,
    pub macros_skipped: usize,
    /// The targets for a rank of the player (`player_ranks` in `[lines]`).
    pub rank_files: usize,
}

impl Plan {
    fn add(&mut self, mut target: Dir, info: &Info) {
        target.push(info.id.clone());
        self.targets.insert(target, info.clone());
    }
}

/// The NPCs of one race and sex, with their factions and classes for fast checks of the conditions.
#[derive(Default)]
struct Group<'a> {
    npcs: Vec<&'a Npc>,
    factions: HashSet<&'a str>,
    classes: HashSet<&'a str>,
    pairs: HashSet<(&'a str, &'a str)>,
}

impl<'a> Group<'a> {
    fn add(&mut self, npc: &'a Npc) {
        self.npcs.push(npc);
        self.factions.insert(&npc.faction);
        self.classes.insert(&npc.class);
        self.pairs.insert((&npc.faction, &npc.class));
    }

    /// Return true if at least one NPC of the group can say the line.
    fn any_match(&self, info: &Info) -> bool {
        let faction = if info.faction == "ffff" { "" } else { info.faction.as_str() };
        match (info.faction.is_empty(), info.class.is_empty()) {
            (false, false) => self.pairs.contains(&(faction, info.class.as_str())),
            (false, true) => self.factions.contains(faction),
            (true, _) => info.class.is_empty() || self.classes.contains(info.class.as_str()),
        }
    }
}

/// Return true if the NPC can say the line: faction, class and cell. The caller checks race and sex.
fn can_say(npc: &Npc, info: &Info, order: &LoadOrder) -> bool {
    matches(npc, info) && order.can_be_in(&npc.actor, &info.cell)
}

/// Return true if the NPC can say the line (faction and class; the caller checks race and sex).
fn matches(npc: &Npc, info: &Info) -> bool {
    if info.faction == "ffff" {
        if !npc.faction.is_empty() {
            return false;
        }
    } else if !info.faction.is_empty() && npc.faction != info.faction {
        return false;
    }
    info.class.is_empty() || npc.class == info.class
}

type GroupKey<'a> = (&'a str, Sex);

/// The speakers of a line: a group of NPCs, or one NPC for a line with an actor condition.
enum Speakers<'a, 'b> {
    Group(&'b Group<'a>),
    One(&'a Npc),
}

/// The text with each run of white space as one space.
fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Calculate the files to make. `base_text` has the text of each line in the base game.
pub fn plan(order: &LoadOrder, index: &VoiceIndex, cfg: &VoiceConfig, base_text: &HashMap<String, String>) -> Plan {
    let planner = Planner::new(order, cfg);
    let mut result = Plan::default();
    let no_paths = HashSet::new();
    for info in order.infos.values().filter(|info| wanted(info, cfg)) {
        if cfg.lines.skip_macros.all() && text::MACRO.is_match(&info.text) {
            result.macros_skipped += 1;
            continue;
        }
        result.lines += 1;
        let paths = index.get(&info.id).unwrap_or(&no_paths);
        if cfg.lines.regenerate_changed && base_text.get(&info.id).is_some_and(|b| norm(b) != norm(&info.text)) {
            result.changed += 1;
            let mut existing: Vec<&Dir> = paths.iter().collect();
            existing.sort();
            for path in existing {
                result.add(path.clone(), info); // replace the old file at the same place in the lookup order
            }
        }
        planner.line(info, paths).plan(&mut result);
    }
    result
}

/// Return true if VoV can play the line: not a voice or journal entry, and not empty.
fn wanted(info: &Info, cfg: &VoiceConfig) -> bool {
    !matches!(info.kind, Kind::Voice | Kind::Journal)
        && (!cfg.lines.greetings_only || info.kind == Kind::Greeting)
        && !info.text.trim().is_empty()
}

/// The speaker groups of the load order, for all lines.
struct Planner<'a> {
    order: &'a LoadOrder,
    cfg: &'a VoiceConfig,
    groups: BTreeMap<GroupKey<'a>, Group<'a>>,
    /// The NPCs of each group that have a voice in voices.toml.
    with_voice: HashMap<GroupKey<'a>, Vec<&'a Npc>>,
}

impl<'a> Planner<'a> {
    fn new(order: &'a LoadOrder, cfg: &'a VoiceConfig) -> Planner<'a> {
        let mut groups: BTreeMap<GroupKey, Group> = BTreeMap::new();
        for npc in order.npcs.values().filter(|n| !n.race.is_empty() && order.in_world(&n.actor)) {
            groups.entry((npc.race.as_str(), npc.sex)).or_default().add(npc);
        }
        let with_voice = groups
            .iter()
            .map(|(key, group)| {
                (*key, group.npcs.iter().copied().filter(|n| cfg.actors.contains_key(&n.actor)).collect())
            })
            .collect();
        Planner { order, cfg, groups, with_voice }
    }

    fn line<'p>(&'p self, info: &'a Info, paths: &'p HashSet<Dir>) -> Line<'a, 'p> {
        // a line that names the rank of the player: a file for each rank (VoV rows 1 and 4)
        let rank_lines = self.cfg.lines.player_ranks && RANK_MACROS.iter().any(|m| text::has_macro(&info.text, m));
        // a line for all factions that names the faction of the speaker, or the rank of the player in it
        let by_faction = (info.faction.is_empty() && text::has_macro(&info.text, "faction")) || rank_lines;
        Line { planner: self, info, paths, rank_lines, by_faction }
    }
}

/// One line and the directories that have a file for it.
struct Line<'a, 'p> {
    planner: &'p Planner<'a>,
    info: &'a Info,
    paths: &'p HashSet<Dir>,
    rank_lines: bool,
    by_faction: bool,
}

impl<'a, 'p> Line<'a, 'p> {
    fn can_say(&self, npc: &Npc) -> bool {
        can_say(npc, self.info, self.planner.order)
    }

    fn has_voice(&self, npc: &Npc) -> bool {
        self.planner.cfg.actors.contains_key(&npc.actor)
    }

    /// Add the targets for the line.
    fn plan(&self, result: &mut Plan) {
        let Some(speakers) = self.speakers(result) else { return };
        if speakers.is_empty() {
            result.elsewhere += 1;
            return;
        }
        let fallback = dir(&["creature"]);
        for ((race, sex), found) in speakers {
            if self.paths.contains(&dir(&[race, sex.dir()])) || self.paths.contains(&fallback) {
                continue;
            }
            match found {
                Speakers::Group(group) if self.paths.is_empty() => self.add_group(result, race, sex, group),
                Speakers::Group(group) => {
                    let npcs = group.npcs.iter().copied().filter(|n| self.can_say(n)).collect();
                    self.add_missing(result, race, sex, npcs);
                }
                Speakers::One(npc) => self.add_missing(result, race, sex, vec![npc]),
            }
        }
    }

    /// The speakers of the line. None if the line needs no more work: a line for a creature, or a line without
    /// a speaker in the game world (the counts of `result` include it).
    fn speakers(&self, result: &mut Plan) -> Option<Vec<(GroupKey<'a>, Speakers<'a, 'p>)>> {
        let (info, order) = (self.info, self.planner.order);
        if info.actor.is_empty() {
            return self.group_speakers(result);
        }
        if order.creatures.contains(&info.actor) {
            if !order.in_world(&info.actor) || !order.can_be_in(&info.actor, &info.cell) {
                result.elsewhere += 1;
            } else if !covered(self.paths, "", "", &info.actor, "") {
                result.add(dir(&["creature", &info.actor]), info);
            }
            return None;
        }
        match order.npcs.get(&info.actor).filter(|n| !n.race.is_empty()) {
            Some(npc) if !order.in_world(&npc.actor) || !order.can_be_in(&npc.actor, &info.cell) => {
                result.elsewhere += 1;
                None
            }
            Some(npc) => Some(vec![((npc.race.as_str(), npc.sex), Speakers::One(npc))]),
            None => {
                result.no_speaker += 1;
                None
            }
        }
    }

    /// The groups that can say a line without an actor condition.
    fn group_speakers(&self, result: &mut Plan) -> Option<Vec<(GroupKey<'a>, Speakers<'a, 'p>)>> {
        let info = self.info;
        let candidates: Vec<(&GroupKey<'a>, &'p Group<'a>)> = self
            .planner
            .groups
            .iter()
            .filter(|((race, s), group)| {
                (info.race.is_empty() || *race == info.race)
                    && info.sex.is_none_or(|x| x == *s)
                    && group.any_match(info)
            })
            .collect();
        if candidates.is_empty() {
            result.no_speaker += 1;
            return None;
        }
        let speakers = candidates
            .into_iter()
            .filter(|(_, group)| info.cell.is_empty() || group.npcs.iter().any(|n| self.can_say(n)))
            .map(|(key, group)| (*key, Speakers::Group(group)))
            .collect();
        Some(speakers)
    }

    /// The usual case: no file for this line at all. Add a file for the group (or for each faction), and a file
    /// for each NPC of the group that has a voice in voices.toml.
    fn add_group(&self, result: &mut Plan, race: &str, sex: Sex, group: &Group) {
        let (info, race_sex) = (self.info, dir(&[race, sex.dir()]));
        let generic = |n: &&Npc| !self.has_voice(n) && self.can_say(n);
        if self.by_faction {
            // VoV row 5: a file for each faction, with the name of the faction in the text
            let factions: BTreeSet<&str> =
                group.npcs.iter().copied().filter(generic).map(|n| n.faction.as_str()).collect();
            for faction in factions {
                if non_members_hear(info, faction) {
                    // a line for one faction needs no faction directory
                    let target = if faction.is_empty() || !info.faction.is_empty() {
                        race_sex.clone()
                    } else {
                        dir(&[race, sex.dir(), faction])
                    };
                    result.add(target, info);
                }
                self.add_ranks(result, &[race, sex.dir()], faction);
            }
        } else if group.npcs.iter().any(generic) {
            result.add(race_sex, info);
        }
        let special = self.planner.with_voice.get(&(race, sex)).map(Vec::as_slice).unwrap_or_default();
        for npc in special.iter().filter(|n| self.can_say(n)) {
            if !self.rank_lines || non_members_hear(info, &npc.faction) {
                result.add(dir(&[race, sex.dir(), &npc.actor]), info);
            }
            self.add_ranks(result, &[race, sex.dir(), &npc.actor], &npc.faction);
        }
    }

    /// Add the files for the speakers that VoV finds no file for.
    fn add_missing(&self, result: &mut Plan, race: &str, sex: Sex, npcs: Vec<&Npc>) {
        let missing: Vec<&Npc> =
            npcs.into_iter().filter(|n| !covered(self.paths, race, sex.dir(), &n.actor, &n.faction)).collect();
        if missing.iter().any(|n| !self.has_voice(n)) {
            result.add(dir(&[race, sex.dir()]), self.info);
        }
        for npc in missing {
            if self.has_voice(npc) {
                result.add(dir(&[race, sex.dir(), &npc.actor]), self.info);
                self.add_ranks(result, &[race, sex.dir(), &npc.actor], &npc.faction);
            } else {
                self.add_ranks(result, &[race, sex.dir()], &npc.faction);
            }
        }
    }

    /// Add a file for each rank of the player in `faction` that the line allows.
    fn add_ranks(&self, result: &mut Plan, base: &[&str], faction: &str) {
        if !self.rank_lines || faction.is_empty() {
            return;
        }
        for rank in player_ranks(self.info, faction, &self.planner.order.names) {
            let number = (rank + 1).to_string(); // VoV counts the ranks from 1
            result.add(dir(&[base, &[faction, number.as_str()]].concat()), self.info);
            result.rank_files += 1;
        }
    }
}

/// The macros of the rank of the player in the faction of the speaker. OpenMW knows both forms of the next rank.
const RANK_MACROS: [&str; 3] = ["pcrank", "pcnextrank", "nextpcrank"];

/// The rank numbers (from 0) of a faction that have a name.
fn rank_numbers(faction: &str, names: &Names) -> Vec<usize> {
    let ranks = names.ranks.get(faction).map(Vec::as_slice).unwrap_or_default();
    ranks.iter().enumerate().filter(|(_, name)| !name.is_empty()).map(|(i, _)| i).collect()
}

/// The ranks of the player (from 0) in `faction` (the faction of the speaker) that the conditions of the line
/// allow. As in OpenMW: without a faction condition for the player, the player must have exactly the rank in the
/// faction of the speaker; with one, at least the rank in that faction.
fn player_ranks(info: &Info, faction: &str, names: &Names) -> Vec<usize> {
    let all = rank_numbers(faction, names);
    match info.pc_rank.map(usize::from) {
        Some(rank) if info.pc_faction.is_empty() => all.into_iter().filter(|r| *r == rank).collect(),
        Some(rank) if info.pc_faction == faction => all.into_iter().filter(|r| *r >= rank).collect(),
        _ => all,
    }
}

/// Return true if a player who is not a member of `faction` (the faction of the speaker) can hear the line. VoV
/// then plays the file without a rank.
fn non_members_hear(info: &Info, faction: &str) -> bool {
    if info.pc_faction.is_empty() { info.pc_rank.is_none() } else { info.pc_faction != faction }
}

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

/// A reference name (an actor ID, or "race/sex") -> the name of its voice and the hash of its clip. The copies of a
/// character have the voice of the first ID (`cloning::merge_copies`).
pub type ReferenceHashes = HashMap<String, (String, String)>;

/// The jobs of a plan: a job for each target. Also return the voices that are missing, with the targets that
/// need them: no entry in voices.toml, or `original` without voice files in the game.
///
/// A job with a cloned voice has the voice `original:<name>` (the name of the voice in `references`), and its
/// cache key uses the hash of the clip. Thus the copies of a character share their texts.
pub fn make_jobs(
    plan: &Plan,
    order: &LoadOrder,
    cfg: &VoiceConfig,
    references: &ReferenceHashes,
) -> (IndexMap<Dir, Job>, BTreeMap<String, Vec<String>>, RemovedMacros) {
    let mut jobs = IndexMap::new();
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
        jobs.insert(target.clone(), Job { path: target.clone(), voice, text: text.clone(), key });
    }
    (jobs, missing, removed)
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
    use crate::bsa::tests::bsa;
    use crate::testutil::{dir as tmp, touch};
    use rstest::rstest;
    use tempfile::TempDir;

    /// The settings with `extra`. The tests make all lines: `greetings_only` and `player_ranks` are not the
    /// defaults if `extra` does not set them.
    fn cfg(extra: &str) -> VoiceConfig {
        let mut cfg = VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://tts\"\nmodel = \"m\"\n{extra}")).unwrap();
        cfg.lines.greetings_only = extra.contains("greetings_only = true");
        cfg.lines.player_ranks = !extra.contains("player_ranks = false");
        cfg
    }

    fn line(id: &str, conditions: &[(&str, &str)]) -> Info {
        let mut info = Info {
            id: id.into(),
            kind: Kind::Topic,
            topic: String::new(),
            text: "Hello.".into(),
            actor: String::new(),
            race: String::new(),
            class: String::new(),
            faction: String::new(),
            sex: None,
            sound: String::new(),
            cell: String::new(),
            pc_rank: None,
            pc_faction: String::new(),
        };
        for (name, value) in conditions {
            let value = value.to_string();
            match *name {
                "actor" => info.actor = value,
                "race" => info.race = value,
                "class" => info.class = value,
                "faction" => info.faction = value,
                "text" => info.text = value,
                "cell" => info.cell = value,
                "pc_rank" => info.pc_rank = value.parse().ok(),
                "pc_faction" => info.pc_faction = value,
                "sex" => info.sex = Some(if value == "f" { Sex::Female } else { Sex::Male }),
                "kind" => {
                    info.kind = match value.as_str() {
                        "voice" => Kind::Voice,
                        "journal" => Kind::Journal,
                        "greeting" => Kind::Greeting,
                        _ => Kind::Topic,
                    }
                }
                _ => panic!("unknown condition {name}"),
            }
        }
        info
    }

    fn person(actor: &str, race: &str, sex: Sex, faction: &str, class: &str) -> Npc {
        let s = |t: &str| t.to_string();
        Npc { actor: s(actor), name: s(actor), race: s(race), sex, faction: s(faction), class: s(class), rank: None }
    }

    fn order(infos: Vec<Info>, creatures: &[&str]) -> LoadOrder {
        let npcs = [
            person("a", "nord", Sex::Male, "", "commoner"),
            person("b", "nord", Sex::Female, "guild", "commoner"),
            person("c", "dark elf", Sex::Male, "", "trader"),
            person("d", "dark elf", Sex::Female, "", "commoner"),
        ];
        let places = [("a", "balmora"), ("b", "balmora"), ("c", "seyda neen, census office"), ("d", "seyda neen")];
        let mut cells: HashMap<String, HashSet<String>> =
            places.iter().map(|(a, c)| (a.to_string(), HashSet::from([c.to_string()]))).collect();
        cells.extend(creatures.iter().map(|c| (c.to_string(), HashSet::from(["bitter coast region".to_string()]))));
        LoadOrder {
            infos: infos.into_iter().map(|i| (i.id.clone(), i)).collect(),
            npcs: npcs.into_iter().map(|n| (n.actor.clone(), n)).collect(),
            creatures: creatures.iter().map(|c| c.to_string()).collect(),
            cells,
            ..LoadOrder::default()
        }
    }

    fn index(entries: &[(&str, &[&[&str]])]) -> VoiceIndex {
        entries.iter().map(|(id, dirs)| (id.to_string(), dirs.iter().map(|d| dir(d)).collect())).collect()
    }

    fn targets(plan: &Plan) -> Vec<String> {
        let mut found: Vec<String> = plan.targets.keys().map(|t| t.join("/")).collect();
        found.sort();
        found
    }

    #[rstest]
    #[case::generic(&[], &["dark elf/f/1", "dark elf/m/1", "nord/f/1", "nord/m/1"])]
    #[case::race(&[("race", "dark elf")], &["dark elf/f/1", "dark elf/m/1"])]
    #[case::sex(&[("sex", "f")], &["dark elf/f/1", "nord/f/1"])]
    #[case::faction(&[("faction", "guild")], &["nord/f/1"])]
    #[case::no_faction(&[("faction", "ffff"), ("race", "nord")], &["nord/m/1"])]
    #[case::class(&[("class", "trader")], &["dark elf/m/1"])]
    #[case::no_speaker(&[("race", "argonian")], &[])]
    #[case::actor(&[("actor", "c")], &["dark elf/m/1"])]
    #[case::creature(&[("actor", "mudcrab")], &["creature/mudcrab/1"])]
    #[case::unknown_actor(&[("actor", "nobody")], &[])]
    fn speakers_of_a_line(#[case] conditions: &[(&str, &str)], #[case] expected: &[&str]) {
        let plan =
            plan(&order(vec![line("1", conditions)], &["mudcrab"]), &VoiceIndex::new(), &cfg(""), &HashMap::new());
        assert_eq!(targets(&plan), expected);
        assert_eq!(plan.no_speaker, expected.is_empty() as usize);
    }

    #[rstest]
    #[case::start_of_the_name("seyda neen", &["dark elf/f/1", "dark elf/m/1"], 0)]
    #[case::whole_name("balmora", &["nord/f/1", "nord/m/1"], 0)]
    #[case::interior("seyda neen, census", &["dark elf/m/1"], 0)]
    #[case::no_actor_there("vivec", &[], 1)]
    fn the_cell_condition_selects_the_actors_there(
        #[case] cell: &str,
        #[case] expected: &[&str],
        #[case] elsewhere: usize,
    ) {
        let plan = plan(&order(vec![line("1", &[("cell", cell)])], &[]), &VoiceIndex::new(), &cfg(""), &HashMap::new());
        assert_eq!((targets(&plan), plan.elsewhere), (expected.iter().map(|s| s.to_string()).collect(), elsewhere));
    }

    #[rstest]
    #[case::placed("", &["a"], &[], &["nord/m/a/1"])]
    #[case::not_in_the_world("", &[], &[], &[])]
    #[case::named_by_a_script("", &[], &["a"], &["nord/m/a/1"])]
    #[case::other_cell("vivec", &["a"], &[], &[])]
    #[case::moved_by_a_script("vivec", &["a", "moving"], &[], &["nord/m/a/1"])]
    fn actor_lines_need_the_actor_in_the_world(
        #[case] cell: &str,
        #[case] flags: &[&str],
        #[case] named: &[&str],
        #[case] expected: &[&str],
    ) {
        let mut order = order(vec![line("1", &[("actor", "a"), ("cell", cell)])], &[]);
        if !flags.contains(&"a") {
            order.cells.remove("a");
        }
        if flags.contains(&"moving") {
            order.moving.insert("a".to_string());
        }
        order.named.extend(named.iter().map(|n| n.to_string()));
        let plan = plan(
            &order,
            &VoiceIndex::new(),
            &cfg("[actors]
a = \"hero\"\n"),
            &HashMap::new(),
        );
        assert_eq!(targets(&plan), expected);
        assert_eq!(plan.elsewhere, expected.is_empty() as usize);
    }

    #[test]
    fn existing_files_are_not_made_again() {
        let infos = vec![line("1", &[("race", "nord")]), line("2", &[])];
        let index = index(&[("1", &[&["nord", "m"], &["nord", "f", "b"]]), ("2", &[&["creature"]])]);
        assert!(plan(&order(infos, &[]), &index, &cfg(""), &HashMap::new()).targets.is_empty());
    }

    #[test]
    fn an_actor_voice_gets_an_actor_directory() {
        let infos =
            vec![line("1", &[("race", "nord"), ("sex", "m")]), line("2", &[("race", "dark elf"), ("sex", "m")])];
        let plan = plan(&order(infos, &[]), &VoiceIndex::new(), &cfg("[actors]\na = \"hero\"\n"), &HashMap::new());
        assert_eq!(targets(&plan), ["dark elf/m/2", "nord/m/a/1"]);
    }

    #[test]
    fn voice_journal_and_empty_lines_are_skipped() {
        let infos = vec![
            line("1", &[("kind", "voice")]),
            line("2", &[("kind", "journal")]),
            line("3", &[("kind", "greeting"), ("race", "nord"), ("sex", "m")]),
            line("4", &[("text", "  ")]),
            line("5", &[("race", "nord")]),
        ];
        let plan =
            plan(&order(infos, &[]), &VoiceIndex::new(), &cfg("[lines]\ngreetings_only = true\n"), &HashMap::new());
        assert_eq!((targets(&plan), plan.lines), (vec!["nord/m/3".to_string()], 1));
    }

    #[rstest]
    #[case::changed("New text.", "", &["nord/m/1", "nord/m/a/1"], 1)]
    #[case::only_spaces("Old  text.", "", &[], 0)]
    #[case::disabled("New text.", "[lines]\nregenerate_changed = false\n", &[], 0)]
    fn changed_lines_replace_the_existing_files(
        #[case] text: &str,
        #[case] extra: &str,
        #[case] expected: &[&str],
        #[case] changed: usize,
    ) {
        let index = index(&[("1", &[&["nord", "m"], &["nord", "m", "a"]])]);
        let base = HashMap::from([("1".to_string(), "Old text.".to_string())]);
        let infos = vec![line("1", &[("text", text), ("race", "nord"), ("sex", "m")])];
        let plan = plan(&order(infos, &[]), &index, &cfg(extra), &base);
        assert_eq!((targets(&plan), plan.changed), (expected.iter().map(|s| s.to_string()).collect(), changed));
    }

    #[test]
    fn skip_macros() {
        let infos = vec![line("1", &[("text", "Hello, %PCName.")])];
        let plan = plan(&order(infos, &[]), &VoiceIndex::new(), &cfg("[lines]\nskip_macros = true\n"), &HashMap::new());
        assert_eq!((plan.targets.len(), plan.macros_skipped), (0, 1));
    }

    #[rstest]
    #[case::race_sex(&["nord/m"], true)]
    #[case::actor(&["nord/m/x"], true)]
    #[case::faction(&["nord/m/guild"], true)]
    #[case::fallback(&["creature"], true)]
    #[case::creature_actor(&["creature/x"], true)]
    #[case::other_sex(&["nord/f"], false)]
    #[case::other_actor(&["nord/m/y"], false)]
    #[case::nothing(&[], false)]
    fn coverage_follows_the_vov_lookup_order(#[case] paths: &[&str], #[case] expected: bool) {
        let paths: HashSet<Dir> = paths.iter().map(|p| dir(&p.split('/').collect::<Vec<_>>())).collect();
        assert_eq!(covered(&paths, "nord", "m", "x", "guild"), expected);
    }

    #[rstest]
    fn the_index_reads_loose_files_and_bsas(tmp: TempDir) {
        let t = tmp.path();
        touch(&t.join("vov/Sound/Vo/AIV/dark elf/f/100.mp3"), b"");
        touch(&t.join("vov/sound/vo/aiv/creature/fargoth/101.MP3"), b"");
        touch(&t.join("vov/Sound/Vo/AIV/readme.txt"), b"");
        let archive = touch(&t.join("tr/TR_Voices.bsa"), &bsa(&["sound\\vo\\aiv\\nord\\m\\200.mp3", "meshes\\x.nif"]));
        let found = voice_index(&[t.join("vov"), t.join("missing")], &[archive]);
        let expected =
            index(&[("100", &[&["dark elf", "f"]]), ("101", &[&["creature", "fargoth"]]), ("200", &[&["nord", "m"]])]);
        assert_eq!(found, expected);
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
        let (jobs, missing, _) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
        let found: Vec<(String, &str, &str)> =
            jobs.values().map(|j| (j.path.join("/"), j.voice.as_str(), j.text.as_str())).collect();
        assert_eq!(found, [("nord/m/a/1".to_string(), "hero", "I am a.")]);
        let missing: Vec<(&str, usize)> = missing.iter().map(|(k, v)| (k.as_str(), v.len())).collect();
        assert_eq!(missing, [("creature", 1), ("dark elf/f", 1)]);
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
        let (jobs, missing, _) = make_jobs(&plan, &order, &cfg, &references);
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
        let (jobs, _, _) = make_jobs(&plan, &order, &cfg, &references);
        let mut found: Vec<(String, &str, &str)> =
            jobs.values().map(|j| (j.path.join("/"), j.voice.as_str(), j.key.as_str())).collect();
        found.sort();
        let key = cache_key(&cfg, "reference:h1", "Hello.");
        assert_eq!(
            found,
            [("nord/m/a/1".into(), "original:a", key.as_str()), ("nord/m/e/1".into(), "original:a", &key)]
        );
    }

    fn names() -> Names {
        let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Names {
            races: map(&[("nord", "Nord"), ("dark elf", "Dark Elf")]),
            classes: map(&[("commoner", "Commoner"), ("trader", "Trader")]),
            factions: map(&[("guild", "Fighters Guild")]),
            ranks: HashMap::from([("guild".to_string(), vec!["Associate".to_string(), "Apprentice".to_string()])]),
        }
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

    #[rstest]
    #[case::all_ranks(&[], &["nord/f/guild/1", "nord/f/guild/1/1", "nord/f/guild/2/1", "nord/m/1"])]
    #[case::exact_rank(&[("pc_rank", "1")], &["nord/f/guild/2/1"])]
    #[case::at_least_a_rank(&[("pc_rank", "0"), ("pc_faction", "guild")], &["nord/f/guild/1/1", "nord/f/guild/2/1", "nord/m/1"])]
    #[case::faction_line(&[("faction", "guild")], &["nord/f/1", "nord/f/guild/1/1", "nord/f/guild/2/1"])]
    fn rank_lines_get_a_file_for_each_rank(#[case] conditions: &[(&str, &str)], #[case] expected: &[&str]) {
        let mut conditions = conditions.to_vec();
        conditions.extend([("race", "nord"), ("text", "You are now a %NextPCRank.")]);
        let mut order = order(vec![line("1", &conditions)], &[]);
        order.names = names();
        let ranked = plan(&order, &VoiceIndex::new(), &cfg(""), &HashMap::new());
        assert_eq!(targets(&ranked), expected);
        let off = plan(&order, &VoiceIndex::new(), &cfg("[lines]\nplayer_ranks = false\n"), &HashMap::new());
        assert!(targets(&off).iter().all(|t| !t.contains("guild/")), "{:?}", targets(&off));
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
        let (jobs, _, removed) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
        let (jobs, _, removed) = make_jobs(&plan, &order, &cfg, &ReferenceHashes::new());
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
