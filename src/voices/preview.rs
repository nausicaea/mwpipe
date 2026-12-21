//! `voices preview`: the files of one line or one character, in a folder of the user with an `index.html`
//! (ADR-0017). The audio comes from the cache of the voices step.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use indexmap::IndexMap;
use serde::Serialize;

use crate::bail;
use crate::util::{Align, Context, Reports, Result, Table, ext_lower, file_name, sorted_dir};

use super::generate::{Job, cached};
use super::jobs::speaker;
use super::records::{Info, LoadOrder};
use super::{Dir, Plan};

/// The page of the folder.
const INDEX: &str = "index.html";
/// The mark in `index.html`: mwpipe removes files only from a folder that has a page with this mark.
const MARK: &str = r#"<meta name="generator" content="mwpipe voices preview">"#;

/// The files that `voices preview` makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    /// The files of the line with this info ID.
    Line(String),
    /// The files that only this NPC or creature uses: its lines, and the files in its own directories.
    Actor(String),
}

impl Filter {
    /// Keep only the targets of the filter in the plan. Stop if there are none, with the reason.
    pub fn apply(&self, plan: &mut Plan, order: &LoadOrder) -> Result<()> {
        match self {
            Filter::Line(id) => {
                if !order.infos.contains_key(id) {
                    bail!("No dialogue line of the load order has the info ID {id:?}.");
                }
                plan.targets.retain(|_, info| info.id == *id);
                if plan.targets.is_empty() {
                    bail!(
                        "The voices step makes no file for the line {id}: VoV or a voice pack has a file for it, the \
                         line has no speaker, its text in [overrides] of voices.toml is empty, or [lines] of voices.toml does not select it (for example \
                         greetings_only = true)."
                    );
                }
            }
            Filter::Actor(name) => {
                let actor = name.to_lowercase();
                if !order.npcs.contains_key(&actor) && !order.creatures.contains(&actor) {
                    bail!("No NPC or creature of the load order has the ID {name:?}.");
                }
                plan.targets.retain(|target, info| info.actor == actor || is_actor_file(target, &actor));
                if plan.targets.is_empty() {
                    bail!(
                        "The voices step makes no file that only {name} uses. The other lines of {name} use the files \
                         of its race and sex: give one of these lines with --line. Or [lines] of voices.toml does \
                         not select the lines of {name} (for example greetings_only = true)."
                    );
                }
            }
        }
        Ok(())
    }
}

/// Return true if the target is in a directory of the actor: `creature/<actor>/...` or `<race>/<sex>/<actor>/...`.
fn is_actor_file(target: &[String], actor: &str) -> bool {
    match &target[..target.len() - 1] {
        [first, name, ..] if first == "creature" => name == actor,
        [_, _, name, ..] => name == actor,
        _ => false,
    }
}

/// One file of the preview (`voices.preview` in the JSON of `--json`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Entry {
    /// The path below Sound/Vo/AIV, without `.mp3`.
    pub path: String,
    pub speaker: String,
    pub voice: String,
    /// The text that the TTS service gets.
    pub text: String,
    /// The name of the file in the folder. None if the file has no audio, or in a dry run.
    pub file: Option<String>,
}

/// The entries of the jobs. `cache`: the audio cache, or None for a dry run (no entry then has a file).
pub fn entries(jobs: &IndexMap<Dir, Job>, plan: &Plan, order: &LoadOrder, cache: Option<&Path>) -> Vec<Entry> {
    let mut entries = Vec::new();
    for (n, (target, job)) in jobs.iter().enumerate() {
        let path = target.join("/");
        let speaker = plan.targets.get(target).map(|info| speaker_name(info, target, order)).unwrap_or_default();
        let file = cache.filter(|cache| cached(cache, job).is_file()).map(|_| preview_name(n + 1, &path));
        entries.push(Entry { path, speaker, voice: job.voice.clone(), text: job.text.clone(), file });
    }
    entries
}

/// The speaker of a file for the user: the name and the ID of a character, or the race and sex of the directory.
fn speaker_name(info: &Info, target: &[String], order: &LoadOrder) -> String {
    let directory = &target[..target.len() - 1];
    if let Some(npc) = speaker(info, directory, order) {
        return if npc.name.is_empty() { npc.actor.clone() } else { format!("{} ({})", npc.name, npc.actor) };
    }
    match directory {
        [first, actor, ..] if first == "creature" => actor.clone(),
        [race, sex, ..] => {
            let race = order.names.races.get(race).unwrap_or(race);
            format!("{race}, {}", if sex == "f" { "female" } else { "male" })
        }
        _ => directory.join("/"),
    }
}

/// The file name in the folder. The IDs come from plugins: the name has only ASCII letters, digits, `-` and `_`,
/// thus it stays in the folder and needs no escape in the page. The number makes it unique.
fn preview_name(number: usize, path: &str) -> String {
    let name: String = path
        .chars()
        .take(100)
        .map(|c| match c {
            '/' => '-',
            c if c.is_ascii_alphanumeric() => c,
            _ => '_',
        })
        .collect();
    format!("{number:04}-{name}.mp3")
}

/// Report the files and their texts.
pub fn report(reports: &mut Reports, entries: &[Entry]) {
    let title = format!("voices: the texts of the {} files of the preview", entries.len());
    reports.write("voices.preview", &title, &entries, || {
        let mut table = Table::new(&[
            ("file", Align::Left),
            ("speaker", Align::Left),
            ("voice", Align::Left),
            ("text", Align::Left),
        ]);
        for entry in entries {
            table.row([&entry.path, &entry.speaker, &entry.voice, &entry.text]);
        }
        table.render()
    });
}

/// Stop if the folder has files, but no page of `voices preview`: mwpipe must not remove files of the user, for
/// example from a music folder. Hidden files (`.DS_Store`) do not count.
pub fn check_folder(folder: &Path) -> Result<()> {
    let ours = fs::read(folder.join(INDEX)).is_ok_and(|page| String::from_utf8_lossy(&page).contains(MARK));
    if !ours && sorted_dir(folder).iter().any(|p| !file_name(p).starts_with('.')) {
        bail!(
            "{} has files that 'voices preview' did not make. The command replaces the contents of the folder. Set \
             VOICE_PREVIEW_DIR to an empty folder.",
            folder.display()
        );
    }
    Ok(())
}

/// Replace the page and the MP3 files of the folder with the files of `entries` from the cache. `entries` are the
/// entries of `jobs`, in the same order.
pub fn write_folder(folder: &Path, jobs: &IndexMap<Dir, Job>, entries: &[Entry], cache: &Path) -> Result<()> {
    fs::create_dir_all(folder).ctx(folder)?;
    check_folder(folder)?;
    // the page first: if a copy fails, the folder has the mark, and the next command can replace its contents
    let index = folder.join(INDEX);
    fs::write(&index, page(entries)).ctx(&index)?;
    for old in sorted_dir(folder).into_iter().filter(|p| ext_lower(p) == "mp3" && !p.is_dir()) {
        fs::remove_file(&old).ctx(&old)?;
    }
    for (job, entry) in jobs.values().zip(entries) {
        if let Some(name) = &entry.file {
            let target = folder.join(name);
            fs::copy(cached(cache, job), &target).ctx(&target)?;
        }
    }
    Ok(())
}

/// The text for HTML, also in an attribute with quotes.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The page: for each file, the speaker, the voice, the text and a player. The browser opens it with `file://`.
fn page(entries: &[Entry]) -> String {
    let mut rows = String::new();
    for entry in entries {
        let audio = match &entry.file {
            Some(file) => format!(r#"<audio controls preload="none" src="{}"></audio>"#, escape(file)),
            None => "no audio".to_string(),
        };
        let _ = writeln!(
            rows,
            "<tr><td>{}<br><small>{}<br>{}</small></td><td>{}</td><td>{audio}</td></tr>",
            escape(&entry.speaker),
            escape(&entry.voice),
            escape(&entry.path),
            escape(&entry.text)
        );
    }
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
{MARK}
<title>mwpipe: voice preview</title>
<style>
:root {{ color-scheme: light dark; }}
body {{ font-family: sans-serif; margin: 2em; }}
table {{ border-collapse: collapse; }}
th, td {{ border-bottom: 1px solid gray; padding: 0.5em; text-align: left; vertical-align: top; }}
</style>
</head>
<body>
<h1>Voice preview</h1>
<table>
<tr><th>Speaker, voice and file</th><th>Text</th><th>Audio</th></tr>
{rows}</table>
</body>
</html>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::super::test_fixtures::{cfg, line, names, order};
    use super::super::{VoiceIndex, dir as target, plan};
    use super::*;
    use crate::testutil::{dir, names_in, touch};
    use rstest::rstest;
    use std::collections::HashMap;
    use tempfile::TempDir;

    /// Line 1 is for all Nords, line 2 only for the NPC a, line 3 for the creature rat, and line 4 has no speaker.
    /// The NPC b has its own voice.
    fn planned() -> (Plan, LoadOrder) {
        let mut order = order(
            vec![
                line("1", &[("race", "nord")]),
                line("2", &[("actor", "a")]),
                line("3", &[("actor", "rat")]),
                line("4", &[("actor", "nobody")]),
            ],
            &["rat"],
        );
        order.names = names();
        let plan = plan(&order, &VoiceIndex::new(), &cfg("[actors]\nb = \"x\"\n"), &HashMap::new());
        (plan, order)
    }

    #[rstest]
    #[case::line(Filter::Line("1".into()), &["nord/f/b/1", "nord/m/1"])]
    #[case::line_of_an_actor(Filter::Line("2".into()), &["nord/m/2"])]
    #[case::actor_condition(Filter::Actor("a".into()), &["nord/m/2"])]
    #[case::actor_directory_and_case(Filter::Actor("B".into()), &["nord/f/b/1"])]
    #[case::creature(Filter::Actor("rat".into()), &["creature/rat/3"])]
    fn a_filter_selects_the_files(#[case] filter: Filter, #[case] expected: &[&str]) {
        let (mut plan, order) = planned();
        filter.apply(&mut plan, &order).unwrap();
        assert_eq!(super::super::test_fixtures::targets(&plan), expected);
    }

    #[rstest]
    #[case::unknown_line(Filter::Line("99".into()), "No dialogue line")]
    #[case::line_without_file(Filter::Line("4".into()), "makes no file for the line 4")]
    #[case::unknown_actor(Filter::Actor("x".into()), "No NPC or creature")]
    #[case::empty_actor(Filter::Actor(String::new()), "No NPC or creature")]
    #[case::actor_without_own_files(Filter::Actor("c".into()), "--line")]
    fn a_filter_without_files_is_an_error(#[case] filter: Filter, #[case] expected: &str) {
        let (mut plan, order) = planned();
        let err = filter.apply(&mut plan, &order).unwrap_err().to_string();
        assert!(err.contains(expected), "{err}");
    }

    #[rstest]
    #[case::npc_of_the_line(&["nord", "m", "2"], "a", "a (a)")]
    #[case::npc_of_the_directory(&["nord", "f", "b", "1"], "", "b (b)")]
    #[case::group(&["dark elf", "f", "1"], "", "Dark Elf, female")]
    #[case::creature(&["creature", "rat", "3"], "rat", "rat")]
    fn the_speaker_is_a_name_or_a_group(#[case] path: &[&str], #[case] actor: &str, #[case] expected: &str) {
        let (_, order) = planned();
        assert_eq!(speaker_name(&line("1", &[("actor", actor)]), &target(path), &order), expected);
    }

    #[rstest]
    #[case::spaces("dark elf/m/12", "0007-dark_elf-m-12.mp3")]
    #[case::unsafe_id("../a\"<ä>\\b/1", "0007-__-a_____b-1.mp3")]
    fn file_names_are_safe(#[case] path: &str, #[case] expected: &str) {
        assert_eq!(preview_name(7, path), expected);
    }

    fn entry(text: &str, file: Option<&str>) -> Entry {
        let s = String::from;
        Entry { path: s("nord/m/1"), speaker: s("O'Brien <x>"), voice: s("v"), text: s(text), file: file.map(s) }
    }

    #[test]
    fn the_page_escapes_the_texts_and_has_a_player_for_each_file() {
        let html = page(&[entry(r#"<script>"A" & B</script>"#, Some("0001-a.mp3")), entry("No.", None)]);
        assert!(html.contains("<td>&lt;script&gt;&quot;A&quot; &amp; B&lt;/script&gt;</td>"), "{html}");
        assert!(html.contains("O&#39;Brien &lt;x&gt;") && !html.contains("<script>"), "{html}");
        assert!(html.contains(r#"<audio controls preload="none" src="0001-a.mp3"></audio>"#), "{html}");
        assert_eq!((html.matches("<audio").count(), html.matches("no audio").count()), (1, 1));
    }

    #[rstest]
    #[case::missing(&[], true)]
    #[case::hidden_file(&[(".DS_Store", "")], true)]
    #[case::own_page(&[("index.html", MARK), ("0001-old.mp3", "")], true)]
    #[case::file_of_the_user(&[("song.mp3", "")], false)]
    #[case::page_of_the_user(&[("index.html", "<html>")], false)]
    fn only_an_empty_folder_or_an_old_preview_is_replaced(
        dir: TempDir,
        #[case] files: &[(&str, &str)],
        #[case] ok: bool,
    ) {
        let folder = dir.path().join("preview");
        for (name, text) in files {
            touch(&folder.join(name), text.as_bytes());
        }
        let result = write_folder(&folder, &IndexMap::new(), &[], dir.path());
        assert_eq!(result.is_ok(), ok, "{result:?}");
        let mut expected: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        if ok {
            expected.retain(|name| name.starts_with('.'));
            expected.push("index.html");
        }
        assert_eq!(names_in(&folder), expected);
    }
}
