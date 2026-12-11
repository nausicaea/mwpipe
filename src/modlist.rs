//! Parse a mod list: one URL on each line. A `#` starts a comment.
//!
//! ```text
//! https://www.nexusmods.com/morrowind/mods/43931                     newest primary file
//! https://www.nexusmods.com/morrowind/mods/43931?tab=files&file_id=1  that exact file
//! nxm://morrowind/mods/43931/files/1                                  same, as an nxm link
//! https://gitlab.com/group/project/-/package_files/1/download         any other HTTPS file ("direct")
//! + <mod url> | 00 Core                                                install only this archive folder of that mod
//! + <mod url> | Step > Group > Option                                  select this option in the FOMOD installer of that mod
//! - k_weather (louder sounds).esp                                    remove this plugin from the load order
//! ! Distant_Seafloor_2.00.esm < Bloodmoon.esm                        load the first plugin before the second plugin (plox rule)
//! ```
//!
//! A plain mod URL uses the primary file of the mod. If a mod has more than one file (for example, separate textures
//! and meshes), add one `?file_id=` line for each file that you want. Put the lines in load order.
//! `build-collection` writes a hint to the log if a line has no file_id and the mod has other current files.
//!
//! If a mod has either/or plugins, mwpipe enables all of them. plox reports this as a `[CONFLICT]`.
//! Use a `-` line to prevent this.
//! If a mod has alternative data folders ("00 Core", "02 Vanilla style", ...), mwpipe installs all of them.
//! Add one `+ url | folder` line for each folder that you want to keep (a path relative to the archive).
//! A `+` line gives the mod by URL (the file ID is optional). You can put these lines anywhere in the list.

use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::bail;
use crate::nexus::{FileId, ModId};
use crate::util::{Error, Result, UrlParts, split_lines};

static NEXUS_MOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^/(?:games/)?([a-z0-9]+)/mods/([0-9]+)").unwrap());
static NXM_MOD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^/mods/([0-9]+)(?:/files/([0-9]+))?").unwrap());
static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|\s)#.*$").unwrap());

/// One mod URL of a mod list, with its game, mod ID and file ID (if the URL has them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModEntry {
    pub url: String,
    pub game: Option<String>, // Nexus game domain, None for direct downloads
    pub mod_id: Option<ModId>,
    pub file_id: Option<FileId>, // None: pick the primary file of the mod
}

/// The values that show that two list lines are the same mod.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ident {
    Nexus { game: Option<String>, mod_id: ModId, file_id: Option<FileId> },
    Url(String),
}

impl ModEntry {
    fn direct(url: &str) -> Self {
        ModEntry { url: url.to_string(), game: None, mod_id: None, file_id: None }
    }

    pub fn is_nexus(&self) -> bool {
        self.mod_id.is_some()
    }

    pub fn ident(&self) -> Ident {
        match self.mod_id {
            Some(mod_id) => Ident::Nexus { game: self.game.clone(), mod_id, file_id: self.file_id },
            None => Ident::Url(self.url.clone()),
        }
    }
}

/// A FOMOD option of a mod list: "Step > Group > Option".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FomodOption {
    pub step: String,
    pub group: String,
    pub option: String,
}

/// What a "+" line chooses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickTarget {
    /// "+ url | folder": a data folder of the mod.
    Folder(String),
    /// "+ url | Step > Group > Option": a FOMOD option.
    Fomod(FomodOption),
}

/// A "+ url | folder" or "+ url | Step > Group > Option" line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub line: usize,
    pub reference: ModEntry,
    pub target: PickTarget,
}

impl Pick {
    /// Return true if this pick names the mod (and the file, if the line has a file ID) with these IDs.
    pub fn applies_to(&self, game: Option<&str>, mod_id: Option<ModId>, file_id: Option<FileId>, url: &str) -> bool {
        let r = &self.reference;
        if !r.is_nexus() {
            return url == r.url;
        }
        game == r.game.as_deref() && mod_id == r.mod_id && (r.file_id.is_none() || r.file_id == file_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModList {
    pub entries: Vec<ModEntry>,
    pub disabled: Vec<String>, // plugin file names from "- name" lines
    pub rules: Vec<String>,    // mlox rule blocks from "! a < b" lines
    pub picks: Vec<Pick>,      // "+ url | ..." lines; a mod is matched once file ids are known
}

/// Parse one URL line of a mod list. Return an error if the URL is not supported.
pub fn parse_entry(line: &str) -> Result<ModEntry> {
    let url = line.trim();
    let parts = UrlParts::split(url);
    let file_id = parts
        .query_param("file_id")
        .filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()))
        .and_then(|v| v.parse().ok());
    let host = parts.hostname();
    let entry = |game: &str, mod_id: &str, file_id: Option<FileId>| ModEntry {
        url: url.to_string(),
        game: Some(game.to_lowercase()),
        mod_id: mod_id.parse().ok(),
        file_id,
    };
    if matches!(parts.scheme.as_str(), "http" | "https")
        && matches!(host.as_str(), "nexusmods.com" | "www.nexusmods.com")
    {
        if let Some(m) = NEXUS_MOD.captures(&parts.path) {
            return Ok(entry(&m[1], &m[2], file_id));
        }
        bail!("this is not a Nexus mod page: {url}");
    }
    if parts.scheme == "nxm" {
        if let Some(m) = NXM_MOD.captures(&parts.path) {
            let file = m.get(2).and_then(|f| f.as_str().parse().ok()).or(file_id);
            return Ok(entry(&host, &m[1], file));
        }
        bail!("this is not an nxm mod link: {url}");
    }
    if parts.scheme == "https" && !host.is_empty() {
        return Ok(ModEntry::direct(url));
    }
    bail!("unsupported URL (use https:// or nxm://): {url}")
}

/// Return all entries in order. Remove duplicates with a warning. Report all bad lines together.
pub fn parse_mod_list(text: &str) -> Result<ModList> {
    let mut entries: Vec<ModEntry> = Vec::new();
    let mut disabled = Vec::new();
    let mut rules = Vec::new();
    let mut picks: Vec<(usize, ModEntry, String)> = Vec::new(); // "+" lines, resolved once every mod line is known
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    for (index, raw) in split_lines(text).into_iter().enumerate() {
        let number = index + 1;
        let stripped = COMMENT.replace(raw, "");
        let line = stripped.trim();
        if line.is_empty() {
            continue;
        }
        let parsed = if let Some(rest) = line.strip_prefix('!') {
            order_rule(rest).map(|rule| rules.push(rule))
        } else if let Some(rest) = line.strip_prefix('+') {
            pick_line(rest).map(|(reference, what)| picks.push((number, reference, what)))
        } else if let Some(rest) = line.strip_prefix('-') {
            disabled_plugin(rest).map(|name| disabled.push(name))
        } else {
            parse_entry(line).map_err(|err| err.to_string()).map(|entry| {
                if seen.insert(entry.ident()) {
                    entries.push(entry);
                } else {
                    log::warn!("line {number}: duplicate, ignored: {line}");
                }
            })
        };
        if let Err(err) = parsed {
            errors.push(format!("line {number}: {err}"));
        }
    }
    let mut parsed_picks = Vec::new();
    for (number, reference, what) in picks {
        match resolve_pick(&entries, number, reference, what) {
            Ok(pick) => parsed_picks.push(pick),
            Err(err) => errors.push(format!("line {number}: {err}")),
        }
    }
    if !errors.is_empty() {
        return Err(Error::new(format!("Invalid mod list:\n  {}", errors.join("\n  "))));
    }
    check_entries(&entries)?;
    Ok(ModList { entries, disabled, rules, picks: parsed_picks })
}

/// A "! first.esp < second.esp" line (without the "!"): an mlox rule block.
fn order_rule(rest: &str) -> std::result::Result<String, String> {
    match rest.split_once('<').map(|(a, b)| (a.trim(), b.trim())) {
        Some((first, second)) if !first.is_empty() && !second.is_empty() => Ok(format!("[Order]\n{first}\n{second}")),
        _ => Err("'!' needs 'first.esp < second.esp'".to_string()),
    }
}

/// A "+ mod url | what" line (without the "+"): the mod and the text after "|". `resolve_pick` checks them when
/// all mod lines are known.
fn pick_line(rest: &str) -> std::result::Result<(ModEntry, String), String> {
    match rest.split_once('|').map(|(a, b)| (a.trim(), b.trim())) {
        Some((reference, what)) if !reference.is_empty() && !what.is_empty() => {
            parse_entry(reference).map(|entry| (entry, what.to_string())).map_err(|err| err.to_string())
        }
        _ => Err("'+' needs 'mod url | archive folder' or 'mod url | step > group > option'".to_string()),
    }
}

/// A "- plugin.esp" line (without the "-"): a plugin to disable.
fn disabled_plugin(rest: &str) -> std::result::Result<String, String> {
    match rest.trim() {
        "" => Err("'-' needs a plugin file name".to_string()),
        name => Ok(name.to_string()),
    }
}

/// The pick of a "+" line. The mod must be in the list once, and the text after "|" is a data folder or a FOMOD
/// choice "step > group > option".
fn resolve_pick(
    entries: &[ModEntry],
    line: usize,
    reference: ModEntry,
    what: String,
) -> std::result::Result<Pick, String> {
    let same = entries
        .iter()
        .filter(|e| {
            (&e.game, e.mod_id) == (&reference.game, reference.mod_id) && (e.is_nexus() || e.url == reference.url)
        })
        .count();
    if same == 0 {
        return Err(format!("'+' names a mod that is not in the list: {}", reference.url));
    }
    if reference.is_nexus() && reference.file_id.is_none() && same > 1 {
        return Err(format!("'+' matches several files of that mod, add ?file_id=N: {}", reference.url));
    }
    let target = if what.contains('>') {
        let parts: Vec<String> = what.split('>').map(|p| p.trim().to_string()).collect();
        let Ok([step, group, option]) = <[String; 3]>::try_from(parts) else {
            return Err("a FOMOD choice is 'step > group > option'".to_string());
        };
        if [&step, &group, &option].iter().any(|p| p.is_empty()) {
            return Err("a FOMOD choice is 'step > group > option'".to_string());
        }
        PickTarget::Fomod(FomodOption { step, group, option })
    } else {
        PickTarget::Folder(what)
    };
    Ok(Pick { line, reference, target })
}

/// Stop if the list has no URL, or URLs of more than one game.
fn check_entries(entries: &[ModEntry]) -> Result<()> {
    if entries.is_empty() {
        bail!("The mod list contains no URLs.");
    }
    let games: BTreeSet<&str> = entries.iter().filter(|e| e.is_nexus()).filter_map(|e| e.game.as_deref()).collect();
    if games.len() > 1 {
        bail!(
            "A collection belongs to one game, but the list has more than one game: {}",
            games.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    pub const LIST: &str = "\
# my list
https://www.nexusmods.com/morrowind/mods/1            # primary file
https://www.nexusmods.com/morrowind/mods/2?tab=files&file_id=22
https://www.nexusmods.com/morrowind/mods/1
nxm://morrowind/mods/3/files/33?key=abc&expires=1
https://gitlab.com/modding-openmw/some-tool/-/package_files/99/download
";
    const MOD1: &str = "https://www.nexusmods.com/morrowind/mods/1\n";

    #[rstest]
    #[case::rule(" a.esp < b.esp", Ok("[Order]\na.esp\nb.esp"))]
    #[case::one_plugin(" a.esp", Err(()))]
    #[case::empty_side(" < b.esp", Err(()))]
    fn order_rules(#[case] rest: &str, #[case] expected: std::result::Result<&str, ()>) {
        assert_eq!(order_rule(rest).as_deref().map_err(|_| ()), expected);
    }

    #[rstest]
    #[case::folder(" https://www.nexusmods.com/morrowind/mods/1 | 00 Core", Some("00 Core"))]
    #[case::no_bar(" https://www.nexusmods.com/morrowind/mods/1", None)]
    #[case::no_target(" https://www.nexusmods.com/morrowind/mods/1 | ", None)]
    #[case::bad_url(" ftp://x | 00 Core", None)]
    fn pick_lines(#[case] rest: &str, #[case] expected: Option<&str>) {
        assert_eq!(pick_line(rest).ok().map(|(_, what)| what).as_deref(), expected);
    }

    #[rstest]
    #[case::folder("00 Core", Ok(PickTarget::Folder("00 Core".into())))]
    #[case::fomod(
        "Main > Textures > 2K",
        Ok(PickTarget::Fomod(FomodOption { step: "Main".into(), group: "Textures".into(), option: "2K".into() }))
    )]
    #[case::two_parts("Main > 2K", Err("a FOMOD choice"))]
    #[case::empty_part("Main > > 2K", Err("a FOMOD choice"))]
    fn pick_targets(#[case] what: &str, #[case] expected: std::result::Result<PickTarget, &str>) {
        let entries = [parse_entry(MOD1.trim()).unwrap()];
        let found = resolve_pick(&entries, 3, entries[0].clone(), what.to_string()).map(|pick| pick.target);
        match expected {
            Ok(target) => assert_eq!(found, Ok(target)),
            Err(start) => assert!(found.unwrap_err().starts_with(start)),
        }
    }

    #[test]
    fn a_pick_needs_its_mod_in_the_list() {
        let other = parse_entry("https://www.nexusmods.com/morrowind/mods/9").unwrap();
        let entries = [parse_entry(MOD1.trim()).unwrap()];
        let err = resolve_pick(&entries, 3, other, "x".into()).unwrap_err();
        assert!(err.starts_with("'+' names a mod that is not in the list"), "{err}");
    }

    #[test]
    fn parse() {
        let (parsed, logs) = crate::util::capture_logs(|| parse_mod_list(LIST).unwrap()); // the repeated mod 1 line is dropped
        let ids: Vec<_> = parsed.entries.iter().map(|e| (e.game.as_deref(), e.mod_id, e.file_id)).collect();
        assert_eq!(
            ids,
            [
                (Some("morrowind"), Some(ModId(1)), None),
                (Some("morrowind"), Some(ModId(2)), Some(FileId(22))),
                (Some("morrowind"), Some(ModId(3)), Some(FileId(33))),
                (None, None, None)
            ]
        );
        assert!(!parsed.entries[3].is_nexus());
        assert!(logs[0].1.contains("line 4: duplicate"));
    }

    #[test]
    fn disable_lines() {
        let parsed = parse_mod_list(&format!("{MOD1}- k_weather (louder sounds).esp  # either/or\n")).unwrap();
        assert_eq!(parsed.disabled, ["k_weather (louder sounds).esp"]);
        assert_eq!(parsed.entries.len(), 1);
        assert!(parse_mod_list(&format!("{MOD1}-\n")).is_err());
    }

    #[test]
    fn order_rule_lines() {
        let parsed = parse_mod_list(&format!("{MOD1}! Distant_Seafloor_2.00.esm < Bloodmoon.esm\n")).unwrap();
        assert_eq!(parsed.rules, ["[Order]\nDistant_Seafloor_2.00.esm\nBloodmoon.esm"]);
        assert!(parse_mod_list(&format!("{MOD1}! only-one.esp\n")).is_err());
    }

    #[test]
    fn pick_lines_may_go_anywhere() {
        let text = "https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/morrowind/mods/2?file_id=22\n\
                    + https://www.nexusmods.com/morrowind/mods/1 | 00 Core\n\
                    + nxm://morrowind/mods/1 | 02 Vanilla style  # note\n\
                    + https://www.nexusmods.com/morrowind/mods/2?file_id=22 | Main > Textures > 2K\n";
        let parsed = parse_mod_list(text).unwrap();
        let picks: Vec<_> = parsed.picks.iter().map(|p| (p.reference.mod_id, p.target.clone())).collect();
        let folder = |name: &str| PickTarget::Folder(name.to_string());
        let option = FomodOption { step: "Main".into(), group: "Textures".into(), option: "2K".into() };
        assert_eq!(
            picks,
            [
                (Some(ModId(1)), folder("00 Core")),
                (Some(ModId(1)), folder("02 Vanilla style")),
                (Some(ModId(2)), PickTarget::Fomod(option))
            ]
        );
    }

    #[rstest]
    #[case::no_mod("+ 00 Core\n")]
    #[case::mod_not_in_the_list("+ https://www.nexusmods.com/morrowind/mods/9 | 00 Core\n")]
    #[case::not_step_group_option("+ https://www.nexusmods.com/morrowind/mods/1 | a > b\n")]
    #[case::nothing_chosen("+ https://www.nexusmods.com/morrowind/mods/1 |\n")]
    fn bad_pick_lines(#[case] bad: &str) {
        assert!(parse_mod_list(&format!("{MOD1}{bad}")).is_err());
    }

    #[test]
    fn pick_of_a_mod_with_two_files_needs_the_file_id() {
        assert!(parse_mod_list(
            "https://www.nexusmods.com/morrowind/mods/1?file_id=1\nhttps://www.nexusmods.com/morrowind/mods/1?file_id=2\n\
             + https://www.nexusmods.com/morrowind/mods/1 | 00 Core\n"
        )
        .is_err());
    }

    #[test]
    fn all_errors_reported() {
        let err = parse_mod_list("ftp://x/y\nhttps://www.nexusmods.com/morrowind/collections/abc\n").unwrap_err();
        assert!(err.to_string().contains("line 1") && err.to_string().contains("line 2"), "{err}");
    }

    #[test]
    fn one_game_only() {
        assert!(
            parse_mod_list("https://www.nexusmods.com/morrowind/mods/1\nhttps://www.nexusmods.com/skyrim/mods/2")
                .is_err()
        );
    }
}
