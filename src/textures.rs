//! Find the textures that meshes use and that no data folder or BSA provides.
//!
//! OpenMW writes "Failed to open image: Resource 'textures/x.dds' not found" to the log only when it shows a mesh
//! for the first time. The message does not show which mod needs the texture. This code scans the NIF meshes that
//! have priority in the data order (later data= entries override earlier entries) for texture names. It reports
//! each name that it cannot resolve. It groups the names by the mod of the mesh.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::util::{Align, Context, Reports, Result, Table, ext_lower, file_name, game_path, sorted_dir, walk_files};

const TEXTURE_EXTS: &[&str] = &["dds", "tga", "bmp", "jpg", "png"]; // OpenMW falls back between these

/// The result of a texture scan: the missing textures, and the mods and meshes that use them.
#[derive(Debug, Default, PartialEq)]
pub struct MissingTextures {
    /// texture (lower case, "textures/" stripped, no extension) -> the meshes that use it
    pub missing: BTreeMap<String, Vec<TextureUser>>,
    pub meshes: usize,
}

/// A mesh that uses a missing texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureUser {
    /// The mod (data folder) of the mesh.
    pub module: String,
    /// The path of the mesh below `meshes/` (lower case).
    pub mesh: PathBuf,
}

impl MissingTextures {
    pub fn by_mod(&self) -> BTreeMap<String, Vec<String>> {
        let mut mods: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (texture, users) in &self.missing {
            for user in users {
                mods.entry(user.module.clone()).or_default().insert(texture.clone());
            }
        }
        mods.into_iter().map(|(m, names)| (m, names.into_iter().collect())).collect()
    }
}

fn clean(raw: &[u8]) -> String {
    let mut text: String = raw.iter().map(|&b| b as char).collect(); // latin-1
    if text.len() > 1 && raw[0] as usize == raw.len() - 1 {
        text.remove(0); // the string's own length prefix
    }
    let mut text = game_path(text.trim());
    if text.contains(':') && text.contains("textures/") {
        // absolute Windows path: keep what follows the textures folder
        text = text.rsplit_once("textures/").map(|(_, rest)| rest.to_string()).unwrap_or(text);
    }
    let mut text = text.trim_start_matches('/');
    while let Some(rest) = text.strip_prefix("./") {
        text = rest;
    }
    text.strip_prefix("textures/").unwrap_or(text).to_string()
}

/// Texture names in a NIF file (lower case, relative to textures/, without extension).
///
/// A name is a run of 3 to 260 printable ASCII characters, then a texture extension, at the end of a run of
/// printable characters. NIF strings have a length prefix. The length byte is printable when it is
/// 0x20-0x7e, so `clean` removes it.
pub fn texture_refs(nif: &[u8]) -> HashSet<String> {
    let printable = |b: u8| (0x20..=0x7e).contains(&b);
    let mut refs = HashSet::new();
    let mut i = 0;
    while i < nif.len() {
        if !printable(nif[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < nif.len() && printable(nif[i]) {
            i += 1;
        }
        let run = &nif[start..i];
        let Some(ext_at) = run.len().checked_sub(4) else { continue };
        let ext = String::from_utf8_lossy(&run[ext_at + 1..]).to_lowercase();
        if run[ext_at] != b'.' || !TEXTURE_EXTS.contains(&ext.as_str()) || ext_at < 3 {
            continue;
        }
        let first = ext_at.saturating_sub(260);
        let name = clean(&run[first..]);
        let name = Path::new(&name).with_extension("");
        let name = name.to_string_lossy();
        let name = name.trim_end_matches(['.', ' ']);
        if !name.is_empty() {
            refs.insert(name.to_string());
        }
    }
    refs
}

fn child(folder: &Path, name: &str) -> Option<PathBuf> {
    let exact = folder.join(name);
    if exact.exists() {
        return Some(exact);
    }
    sorted_dir(folder).into_iter().find(|c| file_name(c).to_lowercase() == name)
}

/// `data_dirs` are in load order (later directories have priority). `archives` are BSAs that are texture sources.
pub fn scan_missing_textures(data_dirs: &[PathBuf], archives: &[PathBuf], mods_dir: &Path) -> MissingTextures {
    let no_ext = |rel: &str| Path::new(rel).with_extension("").to_string_lossy().into_owned();
    let mut available: HashSet<String> = HashSet::new();
    for archive in archives {
        for name in crate::bsa::names(archive) {
            let rel = game_path(&name);
            if let Some(rest) = rel.strip_prefix("textures/") {
                available.insert(no_ext(rest));
            }
        }
    }
    let mut meshes: BTreeMap<String, (PathBuf, PathBuf)> = BTreeMap::new(); // mesh (lower case) -> (data dir, file)
    for root in data_dirs.iter().filter(|r| r.is_dir()) {
        if let Some(tex) = child(root, "textures").filter(|t| t.is_dir()) {
            for path in walk_files(&tex) {
                available.insert(no_ext(&path.strip_prefix(&tex).unwrap_or(&path).to_string_lossy().to_lowercase()));
            }
        }
        if let Some(mesh_dir) = child(root, "meshes").filter(|m| m.is_dir()) {
            for path in walk_files(&mesh_dir).into_iter().filter(|p| ext_lower(p) == "nif") {
                let rel = path.strip_prefix(&mesh_dir).unwrap_or(&path).to_string_lossy().to_lowercase();
                meshes.insert(rel, (root.clone(), path));
            }
        }
    }
    let mut result = MissingTextures { meshes: meshes.len(), ..Default::default() };
    for (rel, (root, path)) in &meshes {
        let Ok(bytes) = fs::read(path) else { continue };
        let mut refs: Vec<String> = texture_refs(&bytes).into_iter().filter(|r| !available.contains(r)).collect();
        refs.sort();
        for texture in refs {
            let user = TextureUser { module: mod_name(root, mods_dir), mesh: PathBuf::from(rel) };
            result.missing.entry(texture).or_default().push(user);
        }
    }
    result
}

/// `<collection>/<mod>[/<sub folder>]` below ModData -> the folder name of the mod. Otherwise, use `<parent>/<folder>`.
fn mod_name(root: &Path, mods_dir: &Path) -> String {
    if let Ok(rel) = root.strip_prefix(mods_dir) {
        let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        parts.get(1).or(parts.first()).cloned().unwrap_or_else(|| file_name(root))
    } else {
        let parent = root.parent().map(file_name).unwrap_or_default();
        if parent.is_empty() { file_name(root) } else { format!("{parent}/{}", file_name(root)) }
    }
}

/// The texture report (`textures` in the JSON of `--json`).
#[derive(Debug, Serialize)]
pub struct TextureReport<'a> {
    /// The number of scanned meshes.
    pub meshes: usize,
    /// The number of missing textures.
    pub missing: usize,
    /// The missing textures for each mod, the mod with the most textures first.
    pub mods: Vec<ModTextures>,
    /// The file with the full list (texture, mod, mesh).
    pub list: Option<&'a Path>,
}

/// The missing textures of one mod.
#[derive(Debug, Serialize)]
pub struct ModTextures {
    #[serde(rename = "mod")]
    pub module: String,
    pub textures: Vec<String>,
}

/// Report the missing textures for each mod, with `examples` names for each mod in the table. Write the full list
/// to `out_file`.
pub fn report(reports: &mut Reports, result: &MissingTextures, out_file: Option<&Path>, examples: usize) -> Result<()> {
    let mut mods: Vec<ModTextures> =
        result.by_mod().into_iter().map(|(module, textures)| ModTextures { module, textures }).collect();
    mods.sort_by_key(|m| std::cmp::Reverse(m.textures.len())); // stable: the names stay sorted
    let list = out_file.filter(|_| !result.missing.is_empty());
    let report = TextureReport { meshes: result.meshes, missing: result.missing.len(), mods, list };
    if result.missing.is_empty() {
        let title = format!("textures: mwpipe found every texture that the {} scanned meshes use", result.meshes);
        reports.write("textures", &title, &report, String::new);
        return Ok(());
    }
    log::warn!(
        "textures: mwpipe did not find {} textures that meshes use in any data folder or BSA",
        result.missing.len()
    );
    reports.write("textures", "textures: the missing textures for each mod", &report, || {
        let mut table = Table::new(&[("mod", Align::Left), ("missing", Align::Right), ("examples", Align::Left)]);
        for m in &report.mods {
            let mut shown = m.textures.iter().take(examples).cloned().collect::<Vec<_>>().join(", ");
            if m.textures.len() > examples {
                shown.push_str(", ...");
            }
            table.row([m.module.clone(), m.textures.len().to_string(), shown]);
        }
        table.render()
    });
    if let Some(out_file) = list {
        let mut text = String::from("texture\tmod\tmesh\n");
        for (texture, users) in &result.missing {
            for user in users {
                let _ = writeln!(text, "{texture}\t{}\t{}", user.module, user.mesh.display());
            }
        }
        if let Some(parent) = out_file.parent() {
            fs::create_dir_all(parent).ctx(parent)?;
        }
        fs::write(out_file, text).ctx(out_file)?;
        log::warn!("textures: the full list is in {}", out_file.display());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bsa::tests::bsa;
    use crate::testutil::capture_reports;
    use crate::testutil::dir;
    use crate::testutil::touch;
    use rstest::rstest;
    use tempfile::TempDir;

    /// A stand-in for a NIF: binary noise around length-prefixed texture names.
    pub fn nif(textures: &[&str]) -> Vec<u8> {
        let mut out = b"NIF\x00".to_vec();
        for t in textures {
            out.extend(b"\x01\x00\x00\x00");
            out.push(u8::try_from(t.len()).unwrap());
            out.extend(t.as_bytes());
            out.extend(b"\x00\x00\x00");
        }
        out
    }

    #[test]
    fn refs_strip_length_prefix_and_textures_dir() {
        let refs =
            texture_refs(&nif(&["bh\\Bh_Fp_Hair_07.tga", "textures\\tx_a.dds", "(dummy name with len 0x28).bmp"]));
        assert!(refs.contains("bh/bh_fp_hair_07"));
        assert!(refs.contains("tx_a"));
    }

    #[rstest]
    #[case::length_prefix(b"\x05a.dds", "a.dds")]
    #[case::other_first_byte(b"\x06a.dds", "\u{6}a.dds")]
    #[case::one_byte(b"\x00", "\u{0}")]
    #[case::textures_folder(b"Textures\\A.DDS", "a.dds")]
    #[case::absolute_windows_path(b"c:\\x\\Textures\\b.dds", "b.dds")]
    #[case::textures_folder_twice(b"textures/x/textures/y.dds", "x/textures/y.dds")]
    #[case::colon_without_textures(b"a:b.dds", "a:b.dds")]
    #[case::dot_folders(b"/./.\\c.dds", "c.dds")]
    fn clean_texture_names(#[case] raw: &[u8], #[case] expected: &str) {
        assert_eq!(clean(raw), expected);
    }

    #[rstest]
    #[case::name_at_the_end(b"\x00a/bc.dds", &["a/bc"])]
    #[case::no_dot(b"\x00abcxdds\x00", &[])]
    #[case::other_extension(b"\x00abc.txt\x00", &[])]
    #[case::name_too_short(b"\x00ab.dds\x00", &[])]
    #[case::shortest_name(b"\x00abc.dds\x00", &["abc"])]
    #[case::two_names(b"\x00abc.tga\x01def.bmp", &["abc", "def"])]
    fn texture_names_in_binary_data(#[case] data: &[u8], #[case] expected: &[&str]) {
        let expected: HashSet<String> = expected.iter().map(ToString::to_string).collect();
        assert_eq!(texture_refs(data), expected);
    }

    #[test]
    fn refs_normalise_odd_paths() {
        let refs = texture_refs(&nif(&[
            "\\textures\\hr\\a.dds",
            "c:\\morrowind\\data files\\textures\\fx_b.tga",
            "tr\\lnd\\c_01..dds",
            ".\\d.dds",
        ]));
        let expected: HashSet<String> = ["hr/a", "fx_b", "tr/lnd/c_01", "d"].map(String::from).into();
        assert_eq!(refs, expected);
    }

    #[rstest]
    fn folder_outside_moddata_is_labelled_with_its_parent(dir: TempDir) {
        let game = dir.path().join("Morrowind/Data Files");
        touch(&game.join("meshes/m.nif"), &nif(&["gone.dds"]));
        let result = scan_missing_textures(&[game], &[], &dir.path().join("ModData"));
        assert_eq!(result.by_mod(), BTreeMap::from([("Morrowind/Data Files".to_string(), vec!["gone".to_string()])]));
    }

    #[rstest]
    fn missing_found_per_mod_and_shadowed_meshes_ignored(dir: TempDir) {
        let mods = dir.path().join("ModData");
        let (a, b) = (mods.join("coll/000 A"), mods.join("coll/001 B"));
        touch(&a.join("Meshes/hair.nif"), &nif(&["hair_ok.tga", "hair_gone.dds"]));
        touch(&a.join("Textures/Hair_OK.DDS"), b"x"); // .tga reference, .dds on disk, other case
        touch(&a.join("Meshes/old.nif"), &nif(&["only_in_old.dds"]));
        touch(&b.join("meshes/OLD.nif"), &nif(&["tx_bsa.dds"])); // overrides A's mesh; its texture is in a BSA
        let archive = touch(&dir.path().join("base.bsa"), &bsa(&["textures\\tx_bsa.dds"]));
        let result = scan_missing_textures(&[a, b], &[archive], &mods);
        assert_eq!(result.missing.keys().collect::<Vec<_>>(), ["hair_gone"]);
        assert_eq!(result.missing["hair_gone"], [TextureUser { module: "000 A".into(), mesh: "hair.nif".into() }]);
    }

    #[test]
    fn nothing_missing() {
        let ((result, out), logs) = crate::util::capture_logs(|| {
            capture_reports(false, |r| report(r, &MissingTextures { meshes: 4, ..Default::default() }, None, 3))
        });
        result.unwrap();
        assert!(logs[0].1.contains("4 scanned meshes"));
        assert!(out.starts_with("textures: mwpipe found every texture that the 4 scanned meshes use\n"), "{out}");
    }

    #[rstest]
    fn missing_textures_are_grouped_by_mod_and_written_to_a_file(dir: TempDir) {
        let user = |m: &str, mesh: &str| vec![TextureUser { module: m.into(), mesh: mesh.into() }];
        let result = MissingTextures {
            meshes: 2,
            missing: BTreeMap::from([
                ("tx_a".to_string(), user("Mod A", "m/a.nif")),
                ("tx_b".to_string(), user("Mod A", "m/b.nif")),
                ("tx_c".to_string(), user("Mod B", "m/c.nif")),
                ("tx_d".to_string(), user("Mod A", "m/d.nif")),
                ("tx_e".to_string(), user("Mod A", "m/e.nif")),
            ]),
        };
        let out = dir.path().join("state/missing.txt");
        let ((r, text), logs) =
            crate::util::capture_logs(|| capture_reports(false, |r| report(r, &result, Some(&out), 2)));
        r.unwrap();
        assert_eq!(
            text,
            "textures: the missing textures for each mod\n\
             mod    missing  examples\n\
             Mod A        4  tx_a, tx_b, ...\n\
             Mod B        1  tx_c\n\n"
        );
        assert!(logs.iter().all(|(_, l)| !l.contains("Mod A")), "{logs:?}");

        let (r, json) = capture_reports(true, |r| report(r, &result, Some(&out), 2));
        r.unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["textures"],
            serde_json::json!({
                "meshes": 2,
                "missing": 5,
                "mods": [
                    {"mod": "Mod A", "textures": ["tx_a", "tx_b", "tx_d", "tx_e"]},
                    {"mod": "Mod B", "textures": ["tx_c"]},
                ],
                "list": out,
            })
        );
        let listing = fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = listing.lines().collect();
        assert_eq!(lines[0], "texture\tmod\tmesh");
        assert!(lines.contains(&"tx_c\tMod B\tm/c.nif"));
    }
}
