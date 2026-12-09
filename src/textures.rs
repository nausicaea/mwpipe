//! Find the textures that meshes use and that no data folder or BSA provides.
//!
//! OpenMW writes "Failed to open image: Resource 'textures/x.dds' not found" to the log only when it shows a mesh
//! for the first time. The message does not show which mod needs the texture. This code scans the NIF meshes that
//! have priority in the data order (later data= entries override earlier entries) for texture names. It reports
//! each name that it cannot resolve. It groups the names by the mod of the mesh.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::util::{Context, Result, ext_lower, file_name, path_str, sorted_dir, split_ext, walk_files};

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
    let mut text = text.replace('\\', "/").trim().to_lowercase();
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
        let name = split_ext(&name).0.trim_end_matches(['.', ' ']);
        if !name.is_empty() {
            refs.insert(name.to_string());
        }
    }
    refs
}

/// File names in a Morrowind (TES3) BSA. Return [] if the file is not a BSA or the code cannot read it.
pub fn bsa_names(path: &Path) -> Vec<String> {
    let read = || -> std::io::Result<Vec<String>> {
        let mut f = fs::File::open(path)?;
        let mut head = [0u8; 12];
        if f.read(&mut head)? < 12 {
            return Ok(Vec::new());
        }
        let word = |i: usize| u64::from(u32::from_le_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]));
        let (magic, hash_offset, count) = (word(0), word(4), word(8));
        if magic != 0x100 {
            return Ok(Vec::new());
        }
        f.seek(SeekFrom::Start(12 + 8 * count + 4 * count))?; // file records, then name offsets
        let mut block = Vec::new();
        f.take(hash_offset.saturating_sub(12 * count)).read_to_end(&mut block)?;
        Ok(block.split(|&b| b == 0).filter(|n| !n.is_empty()).map(|n| n.iter().map(|&b| b as char).collect()).collect())
    };
    read().unwrap_or_default()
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
    let no_ext = |rel: &str| split_ext(rel).0.to_string();
    let mut available: HashSet<String> = HashSet::new();
    for archive in archives {
        for name in bsa_names(archive) {
            let rel = name.replace('\\', "/").to_lowercase();
            if let Some(rest) = rel.strip_prefix("textures/") {
                available.insert(no_ext(rest));
            }
        }
    }
    let mut meshes: BTreeMap<String, (PathBuf, PathBuf)> = BTreeMap::new(); // mesh (lower case) -> (data dir, file)
    for root in data_dirs.iter().filter(|r| r.is_dir()) {
        if let Some(tex) = child(root, "textures").filter(|t| t.is_dir()) {
            for path in walk_files(&tex) {
                available.insert(no_ext(&path_str(path.strip_prefix(&tex).unwrap_or(&path)).to_lowercase()));
            }
        }
        if let Some(mesh_dir) = child(root, "meshes").filter(|m| m.is_dir()) {
            for path in walk_files(&mesh_dir).into_iter().filter(|p| ext_lower(p) == ".nif") {
                let rel = path_str(path.strip_prefix(&mesh_dir).unwrap_or(&path)).to_lowercase();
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

pub fn report(result: &MissingTextures, out_file: Option<&Path>, examples: usize) -> Result<()> {
    if result.missing.is_empty() {
        log::info!("textures: mwpipe found every texture that the {} scanned meshes use", result.meshes);
        return Ok(());
    }
    log::warn!(
        "textures: mwpipe did not find {} textures that meshes use in any data folder or BSA",
        result.missing.len()
    );
    let mut by_mod: Vec<(String, Vec<String>)> = result.by_mod().into_iter().collect();
    by_mod.sort_by_key(|(_, names)| std::cmp::Reverse(names.len())); // stable: the names stay sorted
    for (module, names) in &by_mod {
        let mut shown = names.iter().take(examples).cloned().collect::<Vec<_>>().join(", ");
        if names.len() > examples {
            shown.push_str(", ...");
        }
        log::warn!("  {module}: {} missing, e.g. {shown}", names.len());
    }
    if let Some(out_file) = out_file {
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
        log::warn!("  full list: {}", out_file.display());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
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

    pub fn bsa(names: &[&str]) -> Vec<u8> {
        let block: Vec<u8> = names.iter().flat_map(|n| n.bytes().chain([0])).collect();
        let count = u32::try_from(names.len()).unwrap();
        let mut out = Vec::new();
        for word in [0x100, 12 * count + u32::try_from(block.len()).unwrap(), count] {
            out.extend(u32::to_le_bytes(word));
        }
        out.extend(vec![b'x'; 12 * names.len()]); // records, offsets: not names, so not zero here
        out.extend(&block);
        out.extend(vec![b'h'; 8 * names.len()]); // hashes: not names either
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
    fn bsa_names_are_read(dir: TempDir) {
        let path = touch(&dir.path().join("a.bsa"), &bsa(&["textures\\tx_a.dds", "meshes\\m.nif"]));
        assert_eq!(bsa_names(&path), ["textures\\tx_a.dds", "meshes\\m.nif"]);
        assert_eq!(bsa_names(&touch(&dir.path().join("junk.bsa"), b"x")), [] as [String; 0]);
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
        let (result, logs) =
            crate::util::capture_logs(|| report(&MissingTextures { meshes: 4, ..Default::default() }, None, 3));
        result.unwrap();
        assert!(logs[0].1.contains("4 scanned meshes"));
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
        let (r, logs) = crate::util::capture_logs(|| report(&result, Some(&out), 2));
        r.unwrap();
        let text: String = logs.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("Mod A: 4 missing"));
        assert!(text.contains(", ..."));
        assert!(text.find("Mod A").unwrap() < text.find("Mod B").unwrap());
        let listing = fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = listing.lines().collect();
        assert_eq!(lines[0], "texture\tmod\tmesh");
        assert!(lines.contains(&"tx_c\tMod B\tm/c.nif"));
    }
}
