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
//! The TTS service is a server with the OpenAI-compatible endpoint `POST /v1/audio/speech` (`tts`).

pub mod audio;
pub mod cache;
pub mod cloning;
pub mod config;
mod english;
pub mod estimate;
pub mod filter;
pub mod forget;
pub mod generate;
mod jobs;
pub mod normalize;
pub mod output;
mod plan;
pub mod preview;
pub mod pronunciation;
pub mod records;
mod speed;
mod target;
pub mod text;
pub mod transfer;
pub mod tts;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::util::{Result, file_name, game_path, resolve_ci, sorted_dir, walk_files};

use records::read_load_order;
pub use target::CREATURE;

pub use jobs::{
    ClonedVoice, ClonedVoices, PlanJobs, RemovedMacros, make_jobs, report, report_changed, report_macros,
    unused_dictionaries,
};
pub use plan::{Plan, plan, unknown_plugins, unused_overrides};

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

/// The text with each run of white space as one space.
fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// -- the files that exist ----------------------------------------------------------------------------------

/// Add a path (relative to a data directory or in a BSA) to the index if it is a VoV file. VoV looks only in
/// `creature` and `<race>/<sex>`, and in the directories below them: a file in another place goes into `ignored`.
fn add_to_index(index: &mut VoiceIndex, ignored: &mut Vec<String>, rel: &str) {
    let rel = game_path(rel);
    let parts: Vec<&str> = rel.split('/').collect();
    let Some(file) = parts.last().and_then(|f| f.strip_suffix(".mp3")) else { return };
    if parts.len() < 4 || parts[..3] != AIV {
        return;
    }
    match &parts[3..parts.len() - 1] {
        [] => ignored.push(rel),
        [only] if *only != CREATURE => ignored.push(rel),
        target => {
            index.entry(file.to_string()).or_default().insert(dir(target));
        }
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

/// The VoV files in the loose files of the data directories and in the BSAs. Give a warning about the files that VoV
/// cannot find.
pub fn voice_index(data_dirs: &[PathBuf], archives: &[PathBuf]) -> VoiceIndex {
    let mut index = VoiceIndex::new();
    let mut ignored = Vec::new();
    for root in data_dirs {
        for base in dirs_ci(root, &AIV) {
            for file in walk_files(&base) {
                if let Ok(rel) = file.strip_prefix(root) {
                    add_to_index(&mut index, &mut ignored, &rel.to_string_lossy());
                }
            }
        }
    }
    for archive in archives {
        for name in crate::bsa::names(archive) {
            add_to_index(&mut index, &mut ignored, &name);
        }
    }
    if let Some(example) = ignored.first() {
        log::warn!(
            "voices: VoV cannot find {} files (for example {example}), thus mwpipe ignores them. A voice file must be in \
             Sound/Vo/AIV/creature or Sound/Vo/AIV/<race>/<sex>, or in a directory below them",
            ignored.len()
        );
    }
    index
}

/// Return true if VoV finds a file for this speaker (its lookup order, without the paths with the player rank).
pub fn covered(paths: &HashSet<Dir>, race: &str, sex: &str, actor: &str, faction: &str) -> bool {
    if paths.is_empty() {
        return false;
    }
    for prefix in [vec![race, sex], vec![CREATURE]] {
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

#[cfg(test)]
mod test_fixtures {
    //! The test helpers of the planner and the jobs: settings, lines, NPCs and a load order.

    use super::*;
    use config::VoiceConfig;
    use records::{Info, Kind, LoadOrder, Names, Npc, Sex};

    /// A key of the cache: 64 times the same character.
    pub(super) fn key(c: char) -> String {
        c.to_string().repeat(64)
    }

    /// The settings with `extra`. The tests make all lines: `greetings_only` and `player_ranks` are not the
    /// defaults if `extra` does not set them.
    pub(super) fn cfg(extra: &str) -> VoiceConfig {
        let mut cfg = VoiceConfig::parse(&format!("[tts]\nendpoint = \"http://tts\"\nmodel = \"m\"\n{extra}")).unwrap();
        cfg.lines.greetings_only = extra.contains("greetings_only = true");
        cfg.lines.player_ranks = !extra.contains("player_ranks = false");
        cfg
    }

    pub(super) fn line(id: &str, conditions: &[(&str, &str)]) -> Info {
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
            source: "Morrowind.esm".into(),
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
                "source" => info.source = value,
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

    pub(super) fn person(actor: &str, race: &str, sex: Sex, faction: &str, class: &str) -> Npc {
        let s = |t: &str| t.to_string();
        Npc { actor: s(actor), name: s(actor), race: s(race), sex, faction: s(faction), class: s(class), rank: None }
    }

    pub(super) fn order(infos: Vec<Info>, creatures: &[&str]) -> LoadOrder {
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

    pub(super) fn index(entries: &[(&str, &[&[&str]])]) -> VoiceIndex {
        entries.iter().map(|(id, dirs)| (id.to_string(), dirs.iter().map(|d| dir(d)).collect())).collect()
    }

    pub(super) fn targets(plan: &Plan) -> Vec<String> {
        let mut found: Vec<String> = plan.targets.keys().map(|t| t.join("/")).collect();
        found.sort();
        found
    }

    pub(super) fn names() -> Names {
        let map = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Names {
            races: map(&[("nord", "Nord"), ("dark elf", "Dark Elf")]),
            classes: map(&[("commoner", "Commoner"), ("trader", "Trader")]),
            factions: map(&[("guild", "Fighters Guild")]),
            ranks: HashMap::from([("guild".to_string(), vec!["Associate".to_string(), "Apprentice".to_string()])]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa::tests::bsa;
    use crate::testutil::{dir as tmp, touch};
    use rstest::rstest;
    use tempfile::TempDir;
    use test_fixtures::index;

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
}
