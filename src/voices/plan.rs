//! The plan of the voices step: the speakers of each line, and the files to make for them.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde::Serialize;

use super::config::VoiceConfig;
use super::records::{Info, Kind, LoadOrder, Names, Npc, Sex};
use super::target::{CREATURE, creature_dir};
use super::{Dir, VoiceIndex, covered, dir, norm, text};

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
    /// The lines whose text is different from the base game, in the order of the load order.
    pub changed: Vec<ChangedLine>,
    pub macros_skipped: usize,
    /// The lines with an empty text in `[overrides]`.
    pub overrides_skipped: usize,
    /// The targets for a rank of the player (`player_ranks` in `[lines]`).
    pub rank_files: usize,
}

/// A line whose text a mod changed (`regenerate_changed` in `[lines]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedLine {
    /// The info ID.
    pub id: String,
    /// The source of the line: the plugin that adds it first (`Info::source`), not the mod that changed it.
    pub source: String,
    /// The text in the base game.
    pub old: String,
    /// The text in the load order.
    pub new: String,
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

/// Calculate the files to make. `base_text` has the text of each line in the base game.
pub fn plan(order: &LoadOrder, index: &VoiceIndex, cfg: &VoiceConfig, base_text: &HashMap<String, String>) -> Plan {
    let planner = Planner::new(order, cfg);
    let mut result = Plan::default();
    let no_paths = HashSet::new();
    for info in order.infos.values().filter(|info| wanted(info, cfg)) {
        // the override comes before all other rules, also before the rules for the macros
        let spoken = match cfg.override_for(&info.text) {
            Some("") => {
                result.overrides_skipped += 1;
                continue;
            }
            Some(text) => Cow::Owned(Info { text: text.to_string(), ..info.clone() }),
            None => Cow::Borrowed(info),
        };
        if cfg.lines.skip_macros.all() && text::MACRO.is_match(&spoken.text) {
            result.macros_skipped += 1;
            continue;
        }
        result.lines += 1;
        let paths = index.get(&info.id).unwrap_or(&no_paths);
        if let Some(old) =
            base_text.get(&info.id).filter(|b| cfg.lines.regenerate_changed && norm(b) != norm(&info.text))
        {
            result.changed.push(ChangedLine {
                id: info.id.clone(),
                source: info.source.clone(),
                old: old.clone(),
                new: info.text.clone(),
            });
            let mut existing: Vec<&Dir> = paths.iter().collect();
            existing.sort();
            for path in existing {
                result.add(path.clone(), &spoken); // replace the old file at the same place in the lookup order
            }
        }
        planner.line(&spoken, paths).plan(&mut result);
    }
    result
}

/// Return true if VoV can play the line: not a voice or journal entry, and not empty.
fn playable(info: &Info) -> bool {
    !matches!(info.kind, Kind::Voice | Kind::Journal) && !info.text.trim().is_empty()
}

/// Return true if VoV can play the line, and `[lines]` selects it.
fn wanted(info: &Info, cfg: &VoiceConfig) -> bool {
    playable(info) && (!cfg.lines.greetings_only || info.kind == Kind::Greeting) && selected_source(&info.source, cfg)
}

/// Return true if `plugins` in `[lines]` is empty or has the source (the names are in lower case).
fn selected_source(source: &str, cfg: &VoiceConfig) -> bool {
    let plugins = &cfg.lines.plugins;
    plugins.is_empty() || plugins.contains(&source.to_lowercase())
}

/// Return the names in `plugins` of `[lines]` that are not the source of a line in the load order. A wrong name
/// would select no lines, and the step would then remove the files of all sources.
pub fn unknown_plugins<'a>(order: &LoadOrder, cfg: &'a VoiceConfig) -> Vec<&'a str> {
    let sources: HashSet<String> = order.infos.values().map(|info| info.source.to_lowercase()).collect();
    cfg.lines.plugins.iter().filter(|p| !sources.contains(*p)).map(String::as_str).collect()
}

/// The texts in `[overrides]` that no line of the load order has, for example because a mod changed the text. This
/// includes the lines that `[lines]` does not select: a run for some lines gives no wrong report.
pub fn unused_overrides<'a>(order: &LoadOrder, cfg: &'a VoiceConfig) -> Vec<&'a str> {
    if cfg.overrides.is_empty() {
        return Vec::new();
    }
    let texts: HashSet<String> = order.infos.values().filter(|i| playable(i)).map(|i| norm(&i.text)).collect();
    cfg.overrides.keys().filter(|text| !texts.contains(*text)).map(String::as_str).collect()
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
        let fallback = dir(&[CREATURE]);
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
                result.add(creature_dir(&info.actor), info);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voices::VoiceIndex;
    use crate::voices::test_fixtures::*;
    use rstest::rstest;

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

    #[rstest]
    #[case::all_sources("", &["nord/m/1", "nord/m/2", "nord/m/3"])]
    #[case::one_source("[lines]\nplugins = [\"Tribunal.esm\"]\n", &["nord/m/2"])]
    #[case::case_of_the_name("[lines]\nplugins = [\"tribunal.ESM\", \"Morrowind.esm\"]\n", &["nord/m/1", "nord/m/2"])]
    fn plugins_select_the_sources(#[case] extra: &str, #[case] expected: &[&str]) {
        let infos = vec![
            line("1", &[("race", "nord"), ("sex", "m")]),
            line("2", &[("race", "nord"), ("sex", "m"), ("source", "Tribunal.esm")]),
            line("3", &[("race", "nord"), ("sex", "m"), ("source", "TR_Mainland.esm")]),
        ];
        let plan = plan(&order(infos, &[]), &VoiceIndex::new(), &cfg(extra), &HashMap::new());
        assert_eq!(targets(&plan), expected);
    }

    #[rstest]
    #[case::none("", &[])]
    #[case::known("[lines]\nplugins = [\"MORROWIND.ESM\"]\n", &[])]
    #[case::unknown("[lines]\nplugins = [\"Morrowind.esm\", \"Tribnal.esm\"]\n", &["tribnal.esm"])]
    fn unknown_plugins_are_found(#[case] extra: &str, #[case] expected: &[&str]) {
        let cfg = cfg(extra);
        assert_eq!(unknown_plugins(&order(vec![line("1", &[])], &[]), &cfg), expected);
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
        assert_eq!((targets(&plan), plan.changed.len()), (expected.iter().map(|s| s.to_string()).collect(), changed));
    }

    #[test]
    fn skip_macros() {
        let infos = vec![line("1", &[("text", "Hello, %PCName.")])];
        let plan = plan(&order(infos, &[]), &VoiceIndex::new(), &cfg("[lines]\nskip_macros = true\n"), &HashMap::new());
        assert_eq!((plan.targets.len(), plan.macros_skipped), (0, 1));
    }

    /// The plan of one line for nord/m with a macro. `[lines]` skips the texts with macros, thus the override must
    /// come first. `old`: the text in the base game, where a file of VoV exists.
    #[rstest]
    #[case::no_override("", None, &[], (1, 0, 0))]
    #[case::text_without_macros("\"Hail, %Rank.\" = \"Hail.\"", None, &[("nord/m/1", "Hail.")], (0, 0, 0))]
    #[case::text_with_a_macro("\"Hail, %Rank.\" = \"Hi, %Rank.\"", None, &[], (1, 0, 0))]
    #[case::empty("\"Hail, %Rank.\" = \" \"", None, &[], (0, 1, 0))]
    #[case::part_of_the_text("\"Hail\" = \"Hi\"", None, &[], (1, 0, 0))]
    #[case::other_case("\"hail, %Rank.\" = \"Hi.\"", None, &[], (1, 0, 0))]
    #[case::changed_line("\"Hail, %Rank.\" = \"Hail.\"", Some("Old."), &[("nord/m/1", "Hail.")], (0, 0, 1))]
    #[case::file_of_vov("\"Hail, %Rank.\" = \"Hail.\"", Some("Hail, %Rank."), &[], (0, 0, 0))]
    fn overrides_come_before_the_other_rules(
        #[case] overrides: &str,
        #[case] old: Option<&str>,
        #[case] expected: &[(&str, &str)],
        #[case] counts: (usize, usize, usize),
    ) {
        // the plugin has a line break: it is the same as a space
        let order = order(vec![line("1", &[("race", "nord"), ("sex", "m"), ("text", "Hail,\r\n%Rank.")])], &[]);
        let cfg = cfg(&format!("[lines]\nskip_macros = true\n[overrides]\n{overrides}\n"));
        let index = if old.is_some() { index(&[("1", &[&["nord", "m"]])]) } else { VoiceIndex::new() };
        let base = old.map(|text| ("1".to_string(), text.to_string())).into_iter().collect();
        let plan = plan(&order, &index, &cfg, &base);
        let found: Vec<(String, &str)> = plan.targets.iter().map(|(t, i)| (t.join("/"), i.text.as_str())).collect();
        assert_eq!(found, expected.iter().map(|(t, x)| (t.to_string(), *x)).collect::<Vec<_>>());
        assert_eq!((plan.macros_skipped, plan.overrides_skipped, plan.changed.len()), counts);
        // the report of the changed lines has the text of the plugin
        assert!(plan.changed.iter().all(|c| c.new == "Hail,\r\n%Rank."));
    }

    #[rstest]
    #[case::match_("Hello.", "topic", &[])]
    #[case::white_space(" Hello. ", "topic", &[])]
    #[case::changed_text("Hello!", "topic", &["Hello!"])]
    #[case::journal("Hello.", "journal", &["Hello."])]
    fn unused_overrides_match_no_line(#[case] text: &str, #[case] kind: &str, #[case] expected: &[&str]) {
        // greetings_only does not select the topic, but its override is correct
        let cfg = cfg(&format!("[lines]\ngreetings_only = true\n[overrides]\n\"{text}\" = \"\"\n"));
        assert_eq!(unused_overrides(&order(vec![line("1", &[("kind", kind)])], &[]), &cfg), expected);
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
}
