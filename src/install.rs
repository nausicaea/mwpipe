//! Change a downloaded archive to one or more OpenMW data directories.
//!
//! Strategy for each mod (the first match is used):
//!   1. overrides.json "data": explicit list of folders (paths relative to the archive)
//!   2. FOMOD installer with the recorded choices of the collection
//!   3. Vortex "replicate" mode: copy only the files in `hashes`
//!   4. Heuristic: the shallowest folders that are similar to a Data Files root

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::archives::extract;
use crate::bail;
use crate::collection::Mod;
use crate::fomod::{FomodInstaller, find_module_config};
use crate::util::{
    Context, Error, Result, ext_lower, file_name, move_path, norm_rel, path_str, remove_tree, resolve, resolve_ci,
    safe_join, sorted_dir, split_ext, walk_files,
};

pub const PLUGIN_EXTS: &[&str] = &[".esm", ".esp", ".omwaddon", ".omwgame", ".omwscripts"];
const ARCHIVE_EXTS: &[&str] = &[".bsa", ".ba2"];
const ASSET_DIRS: &[&str] = &[
    "meshes",
    "textures",
    "icons",
    "bookart",
    "sound",
    "music",
    "fonts",
    "splash",
    "video",
    "shaders",
    "l10n",
    "scripts",
    "grass",
    "animations",
    "distantland",
];
const IGNORED_DIRS: &[&str] = &["fomod", "__macosx", "docs", "documentation", "screenshots"];

pub fn is_plugin(path: &Path) -> bool {
    PLUGIN_EXTS.contains(&ext_lower(path).as_str())
}

/// Return true if `path` looks like a Data Files root (a folder with that name, or a folder with plugin
/// files, BSA files or asset folders).
pub fn looks_like_data_root(path: &Path) -> bool {
    if file_name(path).to_lowercase() == "data files" {
        return true;
    }
    sorted_dir(path).iter().any(|child| {
        (child.is_file() && (is_plugin(child) || ARCHIVE_EXTS.contains(&ext_lower(child).as_str())))
            || (child.is_dir() && ASSET_DIRS.contains(&file_name(child).to_lowercase().as_str()))
    })
}

/// Breadth-first search. Take a matching folder as a whole. Do not search inside it.
pub fn find_data_roots(tree: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut queue = vec![tree.to_path_buf()];
    while !queue.is_empty() {
        let level = std::mem::take(&mut queue);
        for folder in level {
            if looks_like_data_root(&folder) {
                roots.push(folder);
            } else {
                queue.extend(
                    sorted_dir(&folder)
                        .into_iter()
                        .filter(|c| c.is_dir() && !IGNORED_DIRS.contains(&file_name(c).to_lowercase().as_str())),
                );
            }
        }
        if !roots.is_empty() {
            break; // only keep the shallowest level that matched
        }
    }
    roots
}

/// Replicate mode: find each listed file in the archive (by path suffix) and copy it.
pub fn install_from_hashes(tree: &Path, hashes: &[Value], dest: &Path) -> Result<usize> {
    let mut index: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for path in walk_files(tree).into_iter().filter(|p| p.is_file()) {
        index.entry(file_name(&path).to_lowercase()).or_default().push(path);
    }
    let mut copied = 0;
    for entry in hashes {
        let Some(raw) = entry.get("path").and_then(Value::as_str) else { continue };
        let want = norm_rel(raw);
        let target = safe_join(dest, &want)
            .map_err(|_| Error::new(format!("replicate: the path {raw:?} is outside the mod folder")))?;
        let name = file_name(Path::new(&want)).to_lowercase();
        let suffix = want.to_lowercase();
        let src = index
            .get(&name)
            .into_iter()
            .flatten()
            .filter(|p| {
                let rel = p.strip_prefix(tree).unwrap_or(p);
                norm_rel(&path_str(rel)).to_lowercase().ends_with(&suffix)
            })
            .min_by_key(|p| p.components().count());
        let Some(src) = src else {
            log::warn!("replicate: {want} is not in the archive");
            continue;
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).ctx(parent)?;
        }
        fs::copy(src, &target).ctx(src)?;
        copied += 1;
    }
    Ok(copied)
}

fn fomod_hints(module: &Mod, archive_name: &str, installer: &FomodInstaller) -> Vec<String> {
    let mut lines = vec![format!(
        "FOMOD options of {} ({archive_name}); [x] is installed now. To choose, add to the mod list: + {} | Step > Group > Option",
        module.name,
        module.list_url()
    )];
    for (step, group, kind, options) in &installer.report {
        for (name, chosen) in options {
            lines.push(format!("  [{}] {step} > {group} > {name}   ({kind})", if *chosen { 'x' } else { ' ' }));
        }
    }
    lines
}

fn folder_hints(module: &Mod, archive_name: &str, tree: &Path, roots: &[PathBuf], picked: &[PathBuf]) -> Vec<String> {
    let chosen: HashSet<PathBuf> = picked.iter().map(|r| resolve(r)).collect();
    let mut lines = vec![format!(
        "{} ({archive_name}) has {} data folders; [x] is installed now. To choose, add to the mod list: + {} | <folder>",
        module.name,
        roots.len(),
        module.list_url()
    )];
    for r in roots {
        let mark = if chosen.contains(&resolve(r)) { 'x' } else { ' ' };
        lines.push(format!("  [{mark}] {}", path_str(r.strip_prefix(tree).unwrap_or(r))));
    }
    lines
}

/// Install `archive` into `mod_dir`. Return its data directories in load order.
///
/// If you give `hints`, it receives lines that describe the choices of the archive (FOMOD options,
/// alternative data folders). The lines also show which choices were installed.
/// `limit` is the maximum size in bytes of the extracted archive and of the FOMOD install.
pub fn install_mod(
    module: &Mod,
    archive: &Path,
    mod_dir: &Path,
    scratch: &Path,
    hints: Option<&mut Vec<String>>,
    limit: u64,
) -> Result<Vec<PathBuf>> {
    let extract_dir = scratch.join("extract");
    let result = (|| {
        let tree = extract(archive, &extract_dir, limit)?;
        remove_tree(mod_dir)?;
        install_tree(module, &file_name(archive), &tree, mod_dir, hints, limit)
    })();
    let _ = remove_tree(&extract_dir);
    result
}

fn install_tree(
    module: &Mod,
    archive_name: &str,
    tree: &Path,
    mod_dir: &Path,
    hints: Option<&mut Vec<String>>,
    limit: u64,
) -> Result<Vec<PathBuf>> {
    let explicit = module.data_override();
    if !explicit.is_empty() {
        let mut roots = Vec::new();
        for rel in &explicit {
            match resolve_ci(tree, rel) {
                Some(found) if found.is_dir() => roots.push(found),
                _ => bail!("{}: override data folder {rel:?} is not in the archive", module.name),
            }
        }
        if let Some(hints) = hints {
            let candidates = find_data_roots(tree);
            if candidates.len() > 1 {
                hints.extend(folder_hints(module, archive_name, tree, &candidates, &roots));
            }
        }
        return move_roots(&roots, mod_dir);
    }

    let fomod_type = module.choices.as_ref().and_then(|c| c.get("type")).and_then(Value::as_str).unwrap_or("fomod");
    if let Some(config) = find_module_config(tree).filter(|_| fomod_type == "fomod") {
        log::info!("{}: running FOMOD installer", module.name);
        let options = module.choices.as_ref().and_then(|c| c.get("options"));
        let mut installer = FomodInstaller::new(&config, options, limit)?;
        installer.install(mod_dir)?;
        if let Some(hints) = hints {
            hints.extend(fomod_hints(module, archive_name, &installer));
        }
        return Ok(vec![mod_dir.to_path_buf()]);
    }

    if let Some(Value::Array(hashes)) = &module.hashes {
        if !hashes.is_empty() {
            let count = install_from_hashes(tree, hashes, mod_dir)?;
            log::info!("{}: replicated {count}/{} files", module.name, hashes.len());
            return Ok(vec![mod_dir.to_path_buf()]);
        }
    }

    let mut roots = find_data_roots(tree);
    if roots.is_empty() {
        log::warn!("{}: no Data Files layout found, using the archive root", module.name);
        roots = vec![tree.to_path_buf()];
    }
    if roots.len() > 1 {
        let names: Vec<String> = roots.iter().map(|r| path_str(r.strip_prefix(tree).unwrap_or(r))).collect();
        log::warn!(
            "{}: {} candidate data folders, adding all of them: {} (to select one, use 'data' in the overrides)",
            module.name,
            roots.len(),
            names.join(", ")
        );
        if let Some(hints) = hints {
            hints.extend(folder_hints(module, archive_name, tree, &roots, &roots));
        }
    }
    move_roots(&roots, mod_dir)
}

pub fn move_roots(roots: &[PathBuf], mod_dir: &Path) -> Result<Vec<PathBuf>> {
    if let [root] = roots {
        if let Some(parent) = mod_dir.parent() {
            fs::create_dir_all(parent).ctx(parent)?;
        }
        move_path(root, mod_dir)?;
        return Ok(vec![mod_dir.to_path_buf()]);
    }
    let mut result = Vec::new();
    for (n, root) in roots.iter().enumerate() {
        let target = mod_dir.join(format!("{n:02} {}", file_name(root)));
        fs::create_dir_all(mod_dir).ctx(mod_dir)?;
        move_path(root, &target)?;
        result.push(target);
    }
    Ok(result)
}

/// Keep only the plugin files that are directly in each data folder. Delete everything else.
///
/// `build-collection` needs the plugins (names, masters) to sort them. It does not need the textures, meshes or sounds.
/// The folders stay, because the install manifest checks that they exist.
pub fn prune_to_plugins(roots: &[PathBuf]) -> Result<()> {
    for root in roots.iter().filter(|r| r.is_dir()) {
        for child in sorted_dir(root) {
            let meta = fs::symlink_metadata(&child).ctx(&child)?;
            if meta.is_dir() {
                fs::remove_dir_all(&child).ctx(&child)?;
            } else if !is_plugin(&child) {
                fs::remove_file(&child).ctx(&child)?;
            }
        }
    }
    Ok(())
}

/// Rename *.DDS to *.dds (the old lowercase-dds-files.sh). This helps the tools that are case-sensitive.
///
/// Only the extension changes. The rest of the name stays as the mod author wrote it. The code never
/// overwrites a file. If another file has the lower-case name, the code keeps both files and writes a warning.
pub fn lowercase_textures(root: &Path) -> Result<()> {
    for path in walk_files(root) {
        let name = file_name(&path);
        let (stem, ext) = split_ext(&name);
        if ext.to_lowercase() != ".dds" || ext == ".dds" {
            continue;
        }
        let target = path.with_file_name(format!("{stem}.dds"));
        if let (Ok(a), Ok(b)) = (fs::metadata(&target), fs::metadata(&path)) {
            if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
                log::warn!("not renaming {}: {} exists already", path.display(), file_name(&target));
                continue;
            }
        }
        fs::rename(&path, &target).ctx(&path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{make_zip, names_in, tmp, touch};
    use serde_json::json;

    #[test]
    fn looks_like_data_root_cases() {
        let dir = tmp();
        let t = dir.path();
        touch(&t.join("with_plugin/A.esp"), b"x");
        touch(&t.join("with_bsa/A.bsa"), b"x");
        touch(&t.join("with_meshes/Meshes/a.nif"), b"x");
        touch(&t.join("other/readme.txt"), b"x");
        fs::create_dir(t.join("Data Files")).unwrap();
        assert!(looks_like_data_root(&t.join("Data Files")));
        for name in ["with_plugin", "with_bsa", "with_meshes"] {
            assert!(looks_like_data_root(&t.join(name)), "{name}");
        }
        assert!(!looks_like_data_root(&t.join("other")));
    }

    #[test]
    fn only_the_shallowest_level_and_no_ignored_folders() {
        let dir = tmp();
        let t = dir.path();
        for f in ["a/Data Files/A.esp", "a/deeper/Data Files/B.esp", "fomod/C.esp", "docs/D.esp"] {
            touch(&t.join(f), b"x");
        }
        assert_eq!(find_data_roots(t), vec![t.join("a/Data Files")]);
    }

    #[test]
    fn data_roots() {
        let dir = tmp();
        let t = dir.path();
        for f in ["Mod v1/00 Core/meshes/a.nif", "Mod v1/01 Patch/Patch.esp", "Mod v1/readme.txt"] {
            touch(&t.join(f), b"x");
        }
        assert_eq!(find_data_roots(t).iter().map(|r| file_name(r)).collect::<Vec<_>>(), ["00 Core", "01 Patch"]);
        let other = tmp();
        touch(&other.path().join("Mod/Data Files/textures/t.dds"), b"x");
        assert_eq!(find_data_roots(other.path()).iter().map(|r| file_name(r)).collect::<Vec<_>>(), ["Data Files"]);
    }

    #[test]
    fn move_roots_one_or_many() {
        let dir = tmp();
        let t = dir.path();
        touch(&t.join("src/one/A.esp"), b"x");
        assert_eq!(move_roots(&[t.join("src/one")], &t.join("out/m")).unwrap(), vec![t.join("out/m")]);
        assert!(t.join("out/m/A.esp").exists());
        touch(&t.join("src/x/X.esp"), b"x");
        touch(&t.join("src/y/Y.esp"), b"x");
        let moved = move_roots(&[t.join("src/x"), t.join("src/y")], &t.join("out/n")).unwrap();
        assert_eq!(moved.iter().map(|p| file_name(p)).collect::<Vec<_>>(), ["00 x", "01 y"]);
        assert!(t.join("out/n/01 y/Y.esp").exists());
    }

    fn install(
        dir: &Path,
        members: &[(&str, &str)],
        module: Option<Mod>,
        hints: Option<&mut Vec<String>>,
    ) -> Result<Vec<PathBuf>> {
        let module = module.unwrap_or_else(|| Mod::new(0, "Mod"));
        let archive = make_zip(&dir.join("m.zip"), members);
        install_mod(&module, &archive, &dir.join("mods/m"), &dir.join("scratch"), hints, crate::archives::DEFAULT_LIMIT)
    }

    #[test]
    fn heuristic_single_data_folder() {
        let dir = tmp();
        let roots = install(dir.path(), &[("Mod/Data Files/A.esp", "a"), ("Mod/readme.txt", "r")], None, None).unwrap();
        assert_eq!(roots, vec![dir.path().join("mods/m")]);
        assert!(dir.path().join("mods/m/A.esp").exists());
        assert!(!dir.path().join("scratch/extract").exists());
    }

    #[test]
    fn several_candidates_are_all_installed_and_hinted() {
        let dir = tmp();
        let mut hints = Vec::new();
        let (roots, logs) = crate::util::capture_logs(|| {
            install(dir.path(), &[("00 Core/A.esp", "a"), ("01 Alt/B.esp", "b")], None, Some(&mut hints)).unwrap()
        });
        assert_eq!(roots.iter().map(|r| file_name(r)).collect::<Vec<_>>(), ["00 00 Core", "01 01 Alt"]);
        assert!(logs.iter().any(|(_, l)| l.contains("2 candidate data folders")));
        assert!(hints.join("\n").contains("[x] 00 Core"));
    }

    #[test]
    fn no_layout_uses_the_archive_root() {
        let dir = tmp();
        let (roots, logs) =
            crate::util::capture_logs(|| install(dir.path(), &[("notes.txt", "n")], None, None).unwrap());
        assert_eq!(roots, vec![dir.path().join("mods/m")]);
        assert!(logs.iter().any(|(_, l)| l.contains("no Data Files layout")));
    }

    fn with_data(folders: &[&str]) -> Mod {
        let mut module = Mod::new(0, "Mod");
        module.overrides.insert("data".into(), json!(folders));
        module
    }

    #[test]
    fn override_data_picks_folders_ignoring_case() {
        let dir = tmp();
        let roots = install(
            dir.path(),
            &[("00 Core/A.esp", "a"), ("02 Patch/P.esp", "p")],
            Some(with_data(&["02 patch"])),
            None,
        )
        .unwrap();
        assert_eq!(roots, vec![dir.path().join("mods/m")]);
        assert!(dir.path().join("mods/m/P.esp").exists());
        assert!(!dir.path().join("mods/m/A.esp").exists());
    }

    #[test]
    fn override_with_missing_folder_is_an_error() {
        let dir = tmp();
        let err = install(dir.path(), &[("00 Core/A.esp", "a")], Some(with_data(&["Nope"])), None).unwrap_err();
        assert!(err.message.contains("\"Nope\""), "{err}");
        assert!(!dir.path().join("scratch/extract").exists());
    }

    #[test]
    fn replicate_mode_copies_only_listed_files() {
        let dir = tmp();
        let mut module = Mod::new(0, "Mod");
        module.hashes = Some(json!([{"path": "Data Files\\A.esp"}]));
        install(dir.path(), &[("x/Data Files/A.esp", "a"), ("x/Data Files/B.esp", "b")], Some(module), None).unwrap();
        assert!(dir.path().join("mods/m/Data Files/A.esp").exists());
        assert!(!dir.path().join("mods/m/Data Files/B.esp").exists());
    }

    #[test]
    fn hashes_copy_by_suffix() {
        let dir = tmp();
        let t = dir.path();
        touch(&t.join("arc/Mod/Data Files/Meshes/A.nif"), b"x");
        touch(&t.join("arc/Mod/Data Files/Extra.esp"), b"x");
        assert_eq!(
            install_from_hashes(&t.join("arc"), &[json!({"path": "meshes\\a.nif"})], &t.join("out")).unwrap(),
            1
        );
        assert!(t.join("out/meshes/a.nif").exists());
        assert!(!t.join("out/Extra.esp").exists());
    }

    #[test]
    fn replicate_path_outside_the_mod_folder_is_rejected() {
        let dir = tmp();
        let tree = dir.path().join("tree");
        touch(&tree.join("x../evil.esp"), b"e");
        let dest = dir.path().join("mods/mod");
        assert!(install_from_hashes(&tree, &[json!({"path": "../evil.esp"})], &dest).is_err());
        assert!(!dir.path().join("mods/evil.esp").exists());
    }

    #[test]
    fn existing_mod_dir_is_replaced() {
        let dir = tmp();
        touch(&dir.path().join("mods/m/old.esp"), b"x");
        install(dir.path(), &[("Data Files/A.esp", "a")], None, None).unwrap();
        assert!(!dir.path().join("mods/m/old.esp").exists());
    }

    #[test]
    fn prune_keeps_only_plugins_in_each_folder() {
        let dir = tmp();
        let d = dir.path().join("d");
        for f in ["A.ESP", "b.omwaddon", "readme.txt", "meshes/a.nif"] {
            touch(&d.join(f), b"x");
        }
        prune_to_plugins(&[d.clone(), dir.path().join("missing")]).unwrap();
        assert_eq!(names_in(&d), ["A.ESP", "b.omwaddon"]);
    }

    #[test]
    fn lowercase_textures_changes_only_the_extension() {
        let dir = tmp();
        let t = dir.path().join("t/Textures");
        touch(&t.join("Tx_Hair.DDS"), b"1");
        touch(&t.join("ok.dds"), b"2");
        touch(&t.join("Tx_Keep.TGA"), b"3");
        lowercase_textures(&dir.path().join("t")).unwrap();
        assert_eq!(names_in(&t), ["Tx_Hair.dds", "Tx_Keep.TGA", "ok.dds"]);
    }

    #[test]
    fn lowercase_textures_never_overwrites() {
        let dir = tmp();
        let t = dir.path().join("t");
        touch(&t.join("Hair.DDS"), b"upper");
        touch(&t.join("Hair.dds"), b"lower");
        let (result, logs) = crate::util::capture_logs(|| lowercase_textures(&t));
        result.unwrap();
        assert!(logs.iter().any(|(level, _)| *level == log::Level::Warn));
        let contents: HashSet<Vec<u8>> = sorted_dir(&t).iter().map(|p| fs::read(p).unwrap()).collect();
        assert!(!contents.is_empty() && contents.iter().all(|c| c == b"upper" || c == b"lower"));
    }
}
