//! The filters of `voices generate`, `voices preview` and `voices forget` (ADR-0026, and ADR-0029 for
//! `--keyword`).

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::bail;
use crate::util::Result;

use super::Plan;
use super::pronunciation::{key, pattern};
use super::records::{Info, LoadOrder};
use super::target::Target;

/// The filters of a command. The values of one filter mean OR, different filters mean AND. A filter without values
/// selects all files. Upper and lower case are the same.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Race IDs.
    pub races: Vec<String>,
    /// `m` and `f`.
    pub sexes: Vec<String>,
    /// The IDs of NPCs and creatures: the files that only this character uses (its lines, and the files in its own
    /// directories).
    pub actors: Vec<String>,
    /// Info IDs.
    pub lines: Vec<String>,
    /// The file names of the sources (`Info::source`).
    pub plugins: Vec<String>,
    /// Words in the text of the line in the load order, before all changes of voices.toml.
    pub keywords: Vec<String>,
}

/// Returns true if a value (in lower case) selects a target of the plan.
type Matches = Box<dyn Fn(&str, &[String], &Info) -> bool>;

/// One filter: its flag, and its values in lower case.
struct Rule {
    flag: &'static str,
    values: Vec<String>,
    matches: Matches,
}

impl Rule {
    fn selects(&self, target: &[String], info: &Info) -> bool {
        self.values.is_empty() || self.values.iter().any(|value| (self.matches)(value, target, info))
    }
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        *self == Filter::default()
    }

    fn rules(&self, order: &LoadOrder) -> Result<[Rule; 6]> {
        let lower = |values: &[String]| values.iter().map(|value| value.trim().to_lowercase()).collect();
        let keywords: Vec<String> = self.keywords.iter().map(|words| key(words)).collect();
        // keyword -> the info IDs of its lines. The plan has the texts of [overrides]: search the load order
        let mut found: HashMap<String, HashSet<String>> = HashMap::new();
        for words in &keywords {
            if words.is_empty() {
                bail!("--keyword needs one or more words.");
            }
            let pattern = match pattern([words.as_str()]) {
                Ok(pattern) => pattern,
                Err(err) => bail!("The text of --keyword is too long: {err}"),
            };
            let lines = order.infos.values().filter(|info| pattern.is_match(&info.text));
            found.insert(words.clone(), lines.map(|info| info.id.clone()).collect());
        }
        Ok([
            Rule {
                flag: "--race",
                values: lower(&self.races),
                matches: Box::new(
                    |value, target, _| matches!(speakers(target), Some(Target::Npc { race, .. }) if race == value),
                ),
            },
            Rule {
                flag: "--sex",
                values: lower(&self.sexes),
                matches: Box::new(
                    |value, target, _| matches!(speakers(target), Some(Target::Npc { sex, .. }) if sex == value),
                ),
            },
            Rule {
                flag: "--actor",
                values: lower(&self.actors),
                matches: Box::new(|value, target, info| {
                    info.actor == value || speakers(target).and_then(|t| t.actor()).is_some_and(|name| name == value)
                }),
            },
            Rule { flag: "--line", values: lower(&self.lines), matches: Box::new(|value, _, info| info.id == value) },
            Rule {
                flag: "--plugin",
                values: lower(&self.plugins),
                matches: Box::new(|value, _, info| info.source.to_lowercase() == value),
            },
            Rule {
                flag: "--keyword",
                values: keywords,
                matches: Box::new(move |value, _, info| found[value].contains(&info.id)),
            },
        ])
    }

    /// Keep only the targets of the filters, and their changed lines, in the plan. Stop if the load order does not have a
    /// value, if no line of the plan has a keyword, or if no target stays, with the reason. Give a warning about each
    /// value that selects no target.
    pub fn apply(&self, plan: &mut Plan, order: &LoadOrder) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let rules = self.rules(order)?;
        check(&rules, plan, order)?;
        plan.targets.retain(|target, info| rules.iter().all(|rule| rule.selects(target, info)));
        if plan.targets.is_empty() {
            bail!("{}", nothing(&rules));
        }
        let ids: HashSet<&str> = plan.targets.values().map(|info| info.id.as_str()).collect();
        plan.changed.retain(|line| ids.contains(line.id.as_str()));
        for rule in &rules {
            for value in &rule.values {
                if !plan.targets.iter().any(|(target, info)| (rule.matches)(value, target, info)) {
                    log::warn!("voices: {} {value} selects no file. The other filters select files", rule.flag);
                }
            }
        }
        Ok(())
    }
}

/// Stop if the load order does not have a value of the filters, or if no line of the plan has a keyword.
fn check(rules: &[Rule; 6], plan: &Plan, order: &LoadOrder) -> Result<()> {
    let [races, sexes, actors, lines, plugins, keywords] = rules.each_ref().map(|rule| &rule.values);
    let known: BTreeSet<&str> = order.npcs.values().map(|npc| npc.race.as_str()).filter(|r| !r.is_empty()).collect();
    if let Some(race) = races.iter().find(|race| !known.contains(race.as_str())) {
        bail!(
            "No NPC of the load order has the race {race:?} (--race). Give the ID of a race: {}. For a creature, use \
             --actor.",
            known.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    if let Some(sex) = sexes.iter().find(|sex| !["m", "f"].contains(&sex.as_str())) {
        bail!("{sex:?} is not a sex (--sex). Use m or f.");
    }
    if let Some(actor) = actors.iter().find(|a| !order.npcs.contains_key(*a) && !order.creatures.contains(*a)) {
        bail!("No NPC or creature of the load order has the ID {actor:?} (--actor).");
    }
    if let Some(line) = lines.iter().find(|line| !order.infos.contains_key(*line)) {
        bail!("No dialogue line of the load order has the info ID {line:?} (--line).");
    }
    if let Some(plugin) = plugins.iter().find(|p| !order.infos.values().any(|i| i.source.to_lowercase() == **p)) {
        bail!(
            "No dialogue line of the load order comes first from {plugin:?} (--plugin). Use the file name of a \
             plugin in openmw.cfg that adds dialogue lines."
        );
    }
    let [.., rule] = rules;
    let found = |words: &str| plan.targets.iter().any(|(target, info)| (rule.matches)(words, target, info));
    if let Some(words) = keywords.iter().find(|words| !found(words)) {
        bail!(
            "The voices step makes no file for a line with the words {words:?} (--keyword). Only whole words match. The \
             filter searches the text of the load order, and not [overrides], [pronunciation] or the values of text \
             macros. Or VoV or a voice pack has the \
             files already, or [lines] of voices.toml does not select the lines (for example greetings_only = true)."
        );
    }
    Ok(())
}

/// The reason why the filters select no file.
fn nothing(rules: &[Rule]) -> String {
    let used: Vec<&Rule> = rules.iter().filter(|rule| !rule.values.is_empty()).collect();
    match used.as_slice() {
        [Rule { flag: "--line", values, .. }] => format!(
            "The voices step makes no file for the line {}: VoV or a voice pack has a file for it, the line has no \
             speaker, its text in [overrides] of voices.toml is empty, or [lines] of voices.toml does not select it \
             (for example greetings_only = true).",
            values.join(", ")
        ),
        [Rule { flag: "--actor", values, .. }] => {
            let names = values.join(", ");
            format!(
                "The voices step makes no file that only {names} uses. The other lines of {names} use the files of \
                 the race and sex: select them with --race and --sex, or give one line with --line. Or [lines] of \
                 voices.toml does not select the lines of {names} (for example greetings_only = true)."
            )
        }
        _ => "The filters select no file. A file must agree with all the filters (for example --race and --sex). VoV \
              or a voice pack can have the files already, or [lines] of voices.toml does not select the lines (for \
              example greetings_only or plugins)."
            .to_string(),
    }
}

/// The speakers of a target (a directory and the info ID).
fn speakers(target: &[String]) -> Option<Target<'_>> {
    Target::of(&target[..target.len() - 1])
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::test_fixtures::{cfg, line, names, order, targets};
    use super::super::{VoiceIndex, plan};
    use super::*;
    use crate::testutil::strings;
    use crate::util::capture_logs;
    use rstest::rstest;
    use std::collections::HashMap;

    /// A filter from flags and values, for example `[("--race", "nord")]`.
    pub fn filter(flags: &[(&str, &str)]) -> Filter {
        let values =
            |flag: &str| strings(&flags.iter().filter(|(f, _)| *f == flag).map(|(_, v)| *v).collect::<Vec<_>>());
        Filter {
            races: values("--race"),
            sexes: values("--sex"),
            actors: values("--actor"),
            lines: values("--line"),
            plugins: values("--plugin"),
            keywords: values("--keyword"),
        }
    }

    /// Line 1 is for all Nords, line 2 only for the NPC a, line 3 for the creature rat, line 4 has no speaker, and line
    /// 5 of Mod.esp is for all Dark Elves. The NPC b has its own voice. Lines 2 and 5 have the name of a town, and the
    /// file of line 3 has a text from `[overrides]`.
    fn planned() -> (Plan, LoadOrder) {
        let mut order = order(
            vec![
                line("1", &[("race", "nord")]),
                line("2", &[("actor", "a"), ("text", "Go to Hla\n Oad, %name.")]),
                line("3", &[("actor", "rat"), ("text", "Squeak.")]),
                line("4", &[("actor", "nobody")]),
                line("5", &[("race", "dark elf"), ("source", "Mod.esp"), ("text", "Hla Oad's boats.")]),
            ],
            &["rat"],
        );
        order.names = names();
        let plan = plan(
            &order,
            &VoiceIndex::new(),
            &cfg(
                "[actors]\nb = \"x\"\n[overrides]\n\"Squeak.\" = \"Eek.\"\n[pronunciation.global]\n\"Hla Oad\" = \"Lah Ode\"\n",
            ),
            &HashMap::new(),
        );
        (plan, order)
    }

    #[rstest]
    #[case::nothing(&[], &["creature/rat/3", "dark elf/f/5", "dark elf/m/5", "nord/f/b/1", "nord/m/1", "nord/m/2"])]
    #[case::line(&[("--line", "1")], &["nord/f/b/1", "nord/m/1"])]
    #[case::line_of_an_actor(&[("--line", "2")], &["nord/m/2"])]
    #[case::actor_condition(&[("--actor", "a")], &["nord/m/2"])]
    #[case::actor_directory_and_case(&[("--actor", "B")], &["nord/f/b/1"])]
    #[case::creature(&[("--actor", "rat")], &["creature/rat/3"])]
    #[case::race_with_its_characters(&[("--race", "Nord")], &["nord/f/b/1", "nord/m/1", "nord/m/2"])]
    #[case::sex(&[("--sex", "F")], &["dark elf/f/5", "nord/f/b/1"])]
    #[case::plugin(&[("--plugin", "mod.ESP")], &["dark elf/f/5", "dark elf/m/5"])]
    #[case::keyword(&[("--keyword", " hla  OAD ")], &["dark elf/f/5", "dark elf/m/5", "nord/m/2"])]
    #[case::keyword_before_the_override(&[("--keyword", "squeak")], &["creature/rat/3"])]
    #[case::keywords(&[("--keyword", "squeak"), ("--keyword", "boats")], &["creature/rat/3", "dark elf/f/5", "dark elf/m/5"])]
    #[case::keyword_and_race(&[("--keyword", "Hla Oad"), ("--race", "nord")], &["nord/m/2"])]
    #[case::or(&[("--line", "2"), ("--line", "3")], &["creature/rat/3", "nord/m/2"])]
    #[case::and(&[("--race", "dark elf"), ("--sex", "m")], &["dark elf/m/5"])]
    #[case::or_and(&[("--race", "dark elf"), ("--race", "nord"), ("--sex", "f")], &["dark elf/f/5", "nord/f/b/1"])]
    fn the_filters_select_the_files(#[case] flags: &[(&str, &str)], #[case] expected: &[&str]) {
        let (mut plan, order) = planned();
        let (result, logs) = capture_logs(|| filter(flags).apply(&mut plan, &order));
        result.unwrap();
        assert_eq!(targets(&plan), expected);
        assert!(logs.is_empty(), "{logs:?}");
    }

    #[rstest]
    #[case::unknown_line(&[("--line", "99")], "No dialogue line")]
    #[case::one_unknown_line(&[("--line", "1"), ("--line", "99")], "\"99\"")]
    #[case::line_without_file(&[("--line", "4")], "makes no file for the line 4")]
    #[case::unknown_actor(&[("--actor", "x")], "No NPC or creature")]
    #[case::empty_actor(&[("--actor", "")], "No NPC or creature")]
    #[case::actor_without_own_files(&[("--actor", "c")], "--race and --sex")]
    #[case::unknown_race(&[("--race", "elf")], "Give the ID of a race: dark elf, nord.")]
    #[case::unknown_sex(&[("--sex", "x")], "Use m or f")]
    #[case::unknown_plugin(&[("--plugin", "Md.esp")], "comes first from \"md.esp\"")]
    #[case::empty_keyword(&[("--keyword", " ")], "needs one or more words")]
    #[case::part_of_a_word(&[("--keyword", "Hla Oa")], "no file for a line with the words \"hla oa\"")]
    #[case::one_unknown_keyword(&[("--keyword", "squeak"), ("--keyword", "Vivec")], "\"vivec\"")]
    #[case::keyword_is_no_pattern(&[("--keyword", "H.a")], "\"h.a\"")]
    #[case::keyword_is_a_spelling(&[("--keyword", "Lah Ode")], "\"lah ode\"")]
    #[case::keyword_is_an_override(&[("--keyword", "Eek")], "\"eek\"")]
    #[case::no_file_for_all_filters(&[("--race", "nord"), ("--plugin", "Mod.esp")], "The filters select no file")]
    fn a_filter_without_files_is_an_error(#[case] flags: &[(&str, &str)], #[case] expected: &str) {
        let (mut plan, order) = planned();
        let err = filter(flags).apply(&mut plan, &order).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    }

    #[test]
    fn a_too_long_keyword_is_an_error() {
        let (mut plan, order) = planned();
        let err = filter(&[("--keyword", &"é".repeat(1_000_000))]).apply(&mut plan, &order).unwrap_err().to_string();
        assert!(err.contains("too long"), "{err}");
    }

    #[test]
    fn a_value_that_selects_no_file_gives_a_warning() {
        let (mut plan, order) = planned();
        let (result, logs) = capture_logs(|| filter(&[("--line", "1"), ("--line", "4")]).apply(&mut plan, &order));
        result.unwrap();
        assert_eq!(targets(&plan), ["nord/f/b/1", "nord/m/1"]);
        let warnings: Vec<_> = logs.iter().filter(|(level, _)| *level == log::Level::Warn).collect();
        assert!(warnings.len() == 1 && warnings[0].1.contains("--line 4 selects no file"), "{logs:?}");
    }
}
