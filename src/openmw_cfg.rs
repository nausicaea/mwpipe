//! Read, rewrite and write openmw.cfg.
//!
//! mwpipe manages four keys: data=, fallback-archive=, content= and groundcover=. The code keeps every other line
//! (encoding, fallback=, comments, ...) in its position. It writes the managed keys as one
//! block at the end, in OpenMW order: archives, data paths, plugins, groundcover.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::bail;
use crate::util::{Context, LINE_BREAKS, Result, decode_cp1252, split_lines, write_atomic};

/// The OpenMW path token for the user data directory.
pub const USERDATA: &str = "?userdata?";
pub const MARKER: &str =
    "# ---- managed by mwpipe: edits to data/content/groundcover/fallback-archive below are overwritten ----";
/// The sections of Morrowind.ini that OpenMW reads as fallback= values. The keys come from the file of the user.
/// `Weather` and `Question` are also the first word of more sections, for example `Weather Clear`.
const INI_SECTIONS: [&str; 13] = [
    "Blood",
    "FontColor",
    "Fonts",
    "Inventory",
    "Level Up",
    "LightAttenuation",
    "Map",
    "Moons",
    "Movies",
    "PixelWater",
    "Question",
    "Water",
    "Weather",
];
/// The only key of `[General]` that OpenMW reads. The other keys there are settings of the original engine.
const WEREWOLF_FOV: (&str, &str) = ("General", "Werewolf FOV");

/// OpenMW path quoting: put the path in double quotes. Put '&' before each '&' and each '"'.
pub fn quote(path: &str) -> String {
    format!("\"{}\"", path.replace('&', "&&").replace('"', "&\""))
}

pub fn unquote(value: &str) -> String {
    let value = value.trim();
    let Some(rest) = value.strip_prefix('"') else {
        return value.to_string();
    };
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => match chars.next() {
                Some(next) => out.push(next),
                None => out.push('&'),
            },
            '"' => break,
            c => out.push(c),
        }
    }
    out
}

/// Split a line at the first '=': (key, value), or None if the line has no '='.
fn partition(line: &str) -> Option<(&str, &str)> {
    line.split_once('=')
}

/// The content of openmw.cfg: the lines that mwpipe keeps and the four keys that it manages.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenMWConfig {
    pub other: Vec<String>, // preserved lines, in order
    pub archives: Vec<String>,
    pub data: Vec<PathBuf>,
    pub content: Vec<String>,
    pub groundcover: Vec<String>,
}

impl OpenMWConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let mut cfg = OpenMWConfig::default();
        if !path.exists() {
            cfg.other = vec!["encoding=win1252".to_string()];
            return Ok(cfg);
        }
        let text = fs::read_to_string(path).ctx(path)?;
        for line in split_lines(&text) {
            if line.trim() == MARKER {
                continue;
            }
            match partition(line) {
                Some((key, value)) if key.trim() == "data" => {
                    cfg.data.push(Path::new(&unquote(value)).components().collect());
                }
                Some((key, value)) if key.trim() == "fallback-archive" => cfg.archives.push(value.trim().to_string()),
                Some((key, value)) if key.trim() == "content" => cfg.content.push(value.trim().to_string()),
                Some((key, value)) if key.trim() == "groundcover" => cfg.groundcover.push(value.trim().to_string()),
                _ => cfg.other.push(line.to_string()),
            }
        }
        while cfg.other.last().is_some_and(|l| l.trim().is_empty()) {
            cfg.other.pop();
        }
        Ok(cfg)
    }

    /// True if this is the global (or "local") openmw.cfg that OpenMW installs. The user must not change it.
    pub fn is_global(&self) -> bool {
        self.other.iter().any(|line| {
            let text = line.trim_start_matches(['#', ' ']);
            text.starts_with("This is the global openmw.cfg file")
                || text.starts_with("This is the local openmw.cfg file")
        })
    }

    // -- path tokens -------------------------------------------------------------------------------

    /// Replace the OpenMW token ?userdata? in data=, data-local= and config= with an absolute path.
    ///
    /// Some tools (GOCoverify 1.1) stop at this token. The user-data= value of this file has priority,
    /// then `default` (OPENMW_DATA_DIR, which is the OpenMW user data directory). Return the number of
    /// values that changed.
    pub fn resolve_userdata(&mut self, default: &Path) -> usize {
        let mut userdata = default.to_path_buf();
        for line in &self.other {
            if let Some((key, value)) = partition(line) {
                let value = PathBuf::from(unquote(value));
                if key.trim() == "user-data" && value.is_absolute() {
                    userdata = value;
                }
            }
        }
        let resolve = |value: &str| -> Option<PathBuf> {
            let rest = value.strip_prefix(USERDATA)?.trim_start_matches(['/', '\\']);
            Some(if rest.is_empty() { userdata.clone() } else { userdata.join(rest) })
        };
        let mut changed = 0;
        for path in &mut self.data {
            if let Some(new) = resolve(&path.to_string_lossy()) {
                *path = new;
                changed += 1;
            }
        }
        for line in &mut self.other {
            if let Some((key, value)) = partition(line) {
                let key = key.trim();
                if (key == "data-local" || key == "config")
                    && let Some(new) = resolve(&unquote(value))
                {
                    *line = format!("{key}={}", quote(&new.to_string_lossy()));
                    changed += 1;
                }
            }
        }
        changed
    }

    // -- fallback= values --------------------------------------------------------------------------

    pub fn fallbacks(&self) -> BTreeMap<String, String> {
        self.other
            .iter()
            .filter_map(|line| line.strip_prefix("fallback="))
            .map(|rest| {
                let (name, value) = rest.split_once(',').unwrap_or((rest, ""));
                (name.to_string(), value.to_string())
            })
            .collect()
    }

    pub fn set_fallback(&mut self, name: &str, value: &str) {
        let line = format!("fallback={name},{value}");
        let prefix = format!("fallback={name},");
        match self.other.iter_mut().find(|existing| existing.starts_with(&prefix)) {
            Some(existing) => *existing = line,
            None => self.other.push(line),
        }
    }

    // -- output ------------------------------------------------------------------------------------

    /// Return the text of openmw.cfg. Return an error if a managed value has a line break.
    pub fn render(&self) -> Result<String> {
        let mut lines = self.other.clone();
        lines.push(String::new());
        lines.push(MARKER.to_string());
        let data: Vec<String> = self.data.iter().map(|p| p.display().to_string()).collect();
        for (key, values) in [
            ("fallback-archive", &self.archives),
            ("data", &data),
            ("content", &self.content),
            ("groundcover", &self.groundcover),
        ] {
            for value in dedupe(values) {
                if value.contains(LINE_BREAKS) || value.contains('\0') {
                    bail!(
                        "openmw.cfg: the {key}= value {value:?} has a line break. Rename the file or remove the mod."
                    );
                }
                lines.push(if key == "data" { format!("{key}={}", quote(&value)) } else { format!("{key}={value}") });
            }
        }
        Ok(lines.join("\n") + "\n")
    }

    pub fn save(&self, path: &Path, backup_dir: Option<&Path>) -> Result<()> {
        let text = self.render()?;
        if let Some(backup_dir) = backup_dir.filter(|_| path.exists()) {
            fs::create_dir_all(backup_dir).ctx(backup_dir)?;
            let backup = backup_dir.join(format!("openmw.cfg.{}", timestamp()));
            fs::copy(path, &backup).ctx(&backup)?;
        }
        write_atomic(path, text)
    }
}

/// The local time as YYYYmmdd-HHMMSS.
fn timestamp() -> String {
    // SAFETY: time() and localtime_r() only write to the values that we give them.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&raw const now, &raw mut tm);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

/// Remove duplicates that differ only in case. Keep the first occurrence.
pub fn dedupe(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    items.iter().filter(|item| seen.insert(item.to_lowercase())).cloned().collect()
}

/// True if the value of this key in Morrowind.ini becomes a fallback= value.
fn is_fallback(section: &str, key: &str) -> bool {
    let numbered = ["Question ", "Weather "].iter().any(|prefix| section.starts_with(prefix));
    numbered || INI_SECTIONS.contains(&section) || (section, key) == WEREWOLF_FOV
}

/// Change the Morrowind.ini settings to fallback= pairs, in the order of the file. The names are those of
/// openmw-iniimporter. OpenMW ignores a name that it does not know.
pub fn import_ini_fallbacks(ini: &Path) -> Result<Vec<(String, String)>> {
    let text = decode_cp1252(&fs::read(ini).ctx(ini)?);
    let mut pairs = Vec::new();
    let mut section = String::new();
    for raw in split_lines(&text) {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']').filter(|&end| end >= 2) {
                section = line[1..end].to_string();
            }
            continue;
        }
        let line = line.split(';').next().unwrap_or("");
        if let Some((key, value)) = partition(line).filter(|(k, v)| !k.is_empty() && !v.is_empty())
            && is_fallback(&section, key)
        {
            pairs.push((format!("{section}_{key}").replace([' ', ':'], "_"), value.to_string()));
        }
    }
    log::info!("imported {} fallback values from {}", pairs.len(), ini.display());
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dir;
    use crate::testutil::touch;
    use rstest::rstest;
    use tempfile::TempDir;

    #[rstest]
    #[case::spaces("/Users/x/Library/Application Support/openmw")]
    #[case::quote_and_ampersand("odd\"&name")]
    fn quote_roundtrip(#[case] value: &str) {
        assert_eq!(unquote(&quote(value)), value);
    }

    #[rstest]
    #[case::clean("/a/b", "/a/b")]
    #[case::repeated_separators("/a//b", "/a/b")]
    #[case::trailing_separator("\"/a/b/\"", "/a/b")]
    #[case::current_folder("/a/./b", "/a/b")]
    fn data_paths_are_normalised(dir: TempDir, #[case] value: &str, #[case] expected: &str) {
        let path = touch(&dir.path().join("openmw.cfg"), format!("data={value}\n").as_bytes());
        assert_eq!(OpenMWConfig::load(&path).unwrap().data, [PathBuf::from(expected)]);
    }

    #[rstest]
    fn preserves_unmanaged_lines(dir: TempDir) {
        let path = touch(
            &dir.path().join("openmw.cfg"),
            b"encoding=win1252\nfallback=A_B,1\ndata=\"/old\"\ncontent=Old.esp\nno-sound=0\n",
        );
        let mut cfg = OpenMWConfig::load(&path).unwrap();
        cfg.data = vec![PathBuf::from("/new dir")];
        cfg.content = vec!["Morrowind.esm".into()];
        cfg.save(&path, None).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("fallback=A_B,1"));
        assert!(text.contains("no-sound=0"));
        assert!(text.contains("data=\"/new dir\""));
        assert!(!text.contains("Old.esp"));
        assert_eq!(OpenMWConfig::load(&path).unwrap().render().unwrap(), text); // stable on reload
    }

    #[rstest]
    fn userdata_token_is_replaced(dir: TempDir) {
        let path = touch(
            &dir.path().join("openmw.cfg"),
            b"encoding=win1252\ndata-local=\"?userdata?data\"\nconfig=?userdata?/extra\ndata=\"?userdata?data\"\ndata=\"?local?x\"\n",
        );
        let mut cfg = OpenMWConfig::load(&path).unwrap();
        assert_eq!(cfg.resolve_userdata(Path::new("/u d")), 3);
        assert_eq!(cfg.data, vec![PathBuf::from("/u d/data"), PathBuf::from("?local?x")]); // the tools read ?local?
        assert!(cfg.other.contains(&"data-local=\"/u d/data\"".to_string()));
        assert!(cfg.other.contains(&"config=\"/u d/extra\"".to_string()));
        assert!(!cfg.render().unwrap().contains("?userdata?"));
        assert_eq!(cfg.resolve_userdata(Path::new("/u d")), 0);
    }

    #[rstest]
    fn user_data_setting_has_priority_for_the_userdata_token(dir: TempDir) {
        let path = touch(&dir.path().join("openmw.cfg"), b"user-data=\"/mine\"\ndata=\"?userdata?data\"\n");
        let mut cfg = OpenMWConfig::load(&path).unwrap();
        cfg.resolve_userdata(Path::new("/default"));
        assert_eq!(cfg.data, vec![PathBuf::from("/mine/data")]);
    }

    #[rstest]
    #[case::numbered_weather("[Weather Thunderstorm]\nThunder Sound ID 0=Thunder0\n", &[("Weather_Thunderstorm_Thunder_Sound_ID_0", "Thunder0")])]
    #[case::weather("[Weather]\nSunrise Time=6\n", &[("Weather_Sunrise_Time", "6")])]
    #[case::question("[Question 10]\nSound=Vo\\Misc\\Chargen Q10\n", &[("Question_10_Sound", "Vo\\Misc\\Chargen Q10")])]
    #[case::comment("[General]\nWerewolf FOV=100 ; comment\n", &[("General_Werewolf_FOV", "100 ")])]
    #[case::other_general_key("[General]\nMax FPS=240\n", &[])]
    #[case::other_section("[Archives]\nArchive 0=Tribunal.bsa\n[Weathervane]\nA=1\n", &[])]
    #[case::empty_value("[Fonts]\nFont 0=\nFont 1=;x\nFont 2=daedric_font\n", &[("Fonts_Font_2", "daedric_font")])]
    #[case::order_of_the_file("[Level Up]\r\nLevel3=B\r\nLevel2=A\r\n", &[("Level_Up_Level3", "B"), ("Level_Up_Level2", "A")])]
    fn ini_import(dir: TempDir, #[case] ini: &str, #[case] expected: &[(&str, &str)]) {
        let ini = touch(&dir.path().join("Morrowind.ini"), ini.as_bytes());
        let pairs = import_ini_fallbacks(&ini).unwrap();
        let pairs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(pairs, expected);
    }

    #[rstest]
    fn all_sections_of_the_engine_are_imported(
        #[values(
            "Blood",
            "FontColor",
            "Fonts",
            "Inventory",
            "Level Up",
            "LightAttenuation",
            "Map",
            "Moons",
            "Movies",
            "PixelWater",
            "Water",
            "Weather",
            "Weather Blizzard",
            "Question 1"
        )]
        section: &str,
    ) {
        assert!(is_fallback(section, "Any Key"));
    }

    #[rstest]
    #[case::global("# This is the global openmw.cfg file. Do not modify!", true)]
    #[case::local("# This is the local openmw.cfg file. Do not modify!", true)]
    #[case::user_file("encoding=win1252", false)]
    fn is_global(#[case] line: &str, #[case] expected: bool) {
        let cfg = OpenMWConfig { other: vec![line.to_string()], ..Default::default() };
        assert_eq!(cfg.is_global(), expected);
    }

    #[rstest]
    #[case::content(OpenMWConfig { content: vec!["x.esp\ndata=\"/injected\"".into()], ..Default::default() })]
    #[case::archive(OpenMWConfig { archives: vec!["a.bsa\rcontent=b.esp".into()], ..Default::default() })]
    #[case::data(OpenMWConfig { data: vec![PathBuf::from("/a\u{2028}b")], ..Default::default() })]
    fn managed_value_with_a_line_break_is_rejected(#[case] cfg: OpenMWConfig) {
        assert!(cfg.render().is_err());
    }

    #[test]
    fn normal_values_render() {
        let cfg =
            OpenMWConfig { content: vec!["A & B.esp".into()], data: vec![PathBuf::from("/a b")], ..Default::default() };
        let text = cfg.render().unwrap();
        assert!(text.contains("content=A & B.esp\n"));
        assert!(text.contains("data=\"/a b\"\n"));
    }
}
