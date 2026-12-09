//! Plugin files: the load order by name, the TES3 header (masters) and the groundcover and Lua detection.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::install::is_plugin;
use crate::util::{decode_cp1252, ext_lower, file_name, is_inside, sorted_dir};

use super::Plugins;

/// Map each lower-case plugin name to its file. Use the OpenMW rule: later data directories have priority.
pub fn plugins_by_name(data_dirs: &[PathBuf]) -> Plugins {
    let mut found = Plugins::new();
    for root in data_dirs.iter().filter(|r| r.is_dir()) {
        for path in sorted_dir(root).into_iter().filter(|p| p.is_file() && is_plugin(p)) {
            let key = file_name(&path).to_lowercase();
            found.shift_remove(&key); // re-insert to keep data order
            found.insert(key, path);
        }
    }
    found
}

/// Read the header record of a TES3-format plugin: its data. None for anything else.
fn tes3_header(path: &Path) -> Option<(fs::File, Vec<u8>)> {
    let mut f = fs::File::open(path).ok()?;
    let mut head = [0u8; 16];
    f.read_exact(&mut head).ok()?;
    if &head[..4] != b"TES3" {
        return None;
    }
    let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
    let mut data = Vec::new();
    (&mut f).take(size).read_to_end(&mut data).ok()?;
    Some((f, data))
}

/// The sub-records of a record body: (tag, data).
fn subrecords(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut pos = 0;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let tag = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let body = &data[(pos + 8).min(data.len())..(pos + 8).saturating_add(size).min(data.len())];
        pos = pos.saturating_add(8).saturating_add(size);
        Some((tag, body))
    })
}

/// A string sub-record: the text up to the first NUL.
fn zstring(data: &[u8]) -> String {
    decode_cp1252(data.split(|&b| b == 0).next().unwrap_or(&[]))
}

/// Master names from the header of a TES3-format plugin. Empty for anything else (scripts, files that cannot be read).
pub(super) fn plugin_masters(path: &Path) -> Vec<String> {
    if !matches!(ext_lower(path).as_str(), ".esp" | ".esm" | ".omwaddon" | ".omwgame") {
        return Vec::new();
    }
    let Some((_, data)) = tes3_header(path) else { return Vec::new() };
    subrecords(&data).filter(|(tag, _)| *tag == b"MAST").map(|(_, body)| zstring(body)).collect()
}

/// Return true if the plugin is an OpenMW groundcover plugin, which belongs on a groundcover= line.
///
/// OpenMW uses a static as groundcover only if its model is in meshes/grass/. A groundcover plugin has
/// only STAT and CELL records, at least one STAT record, and each of its statics uses a model in grass/.
/// The scan stops at the first record of a different type. Thus the scan of a large normal plugin is fast.
/// References to IDs that the plugin does not define are permitted: OpenMW ignores them in groundcover.
pub(super) fn is_groundcover_plugin(path: &Path) -> bool {
    if !matches!(ext_lower(path).as_str(), ".esp" | ".esm" | ".omwaddon") {
        return false;
    }
    let Some((mut f, _)) = tes3_header(path) else { return false };
    let mut statics = 0;
    loop {
        let mut head = [0u8; 16];
        let n = read_up_to(&mut f, &mut head);
        if n == 0 {
            return statics > 0;
        }
        if n < 16 {
            return false;
        }
        let tag = &head[..4];
        let size = u64::from(u32::from_le_bytes([head[4], head[5], head[6], head[7]]));
        match tag {
            b"CELL" => {
                if f.seek(SeekFrom::Current(size.cast_signed())).is_err() {
                    return false;
                }
            }
            b"STAT" => {
                let mut body = Vec::new();
                if (&mut f).take(size).read_to_end(&mut body).is_err() || body.len() as u64 != size {
                    return false;
                }
                let model = subrecords(&body).find(|(t, _)| *t == b"MODL").map(|(_, b)| zstring(b));
                let in_grass = model
                    .is_some_and(|m| m.replace('\\', "/").to_lowercase().trim_start_matches('/').starts_with("grass/"));
                if !in_grass {
                    return false;
                }
                statics += 1;
            }
            _ => return false,
        }
    }
}

fn read_up_to(f: &mut fs::File, buf: &mut [u8]) -> usize {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    n
}

/// Return the groundcover plugins of the installed mods (lower-case names), in data order.
pub(super) fn detect_groundcover(available: &Plugins, mod_roots: &[PathBuf], skip: &HashSet<String>) -> Vec<String> {
    let found: Vec<String> = available
        .iter()
        .filter(|(key, path)| {
            !skip.contains(*key) && mod_roots.iter().any(|root| is_inside(root, path)) && is_groundcover_plugin(path)
        })
        .map(|(key, _)| key.clone())
        .collect();
    if !found.is_empty() {
        let names: Vec<String> = found.iter().map(|k| file_name(&available[k])).collect();
        log::info!("groundcover plugins (groundcover=, not content=): {}", names.join(", "));
    }
    found
}

/// Return true if the plugin or one of its masters has OpenMW LUAL records. tes3cmd rejects these records.
pub(super) fn needs_lua_records(path: &Path, available: &Plugins, seen: &mut HashSet<PathBuf>) -> bool {
    let Ok(bytes) = fs::read(path) else { return false };
    if bytes.windows(4).any(|w| w == b"LUAL") {
        return true;
    }
    seen.insert(path.to_path_buf());
    plugin_masters(path).iter().any(|m| {
        available
            .get(&m.to_lowercase())
            .is_some_and(|master| !seen.contains(master) && needs_lua_records(master, available, seen))
    })
}

/// Remove the plugins that have masters that are not in the content list. The OpenMW tools stop when they find such plugins.
pub(super) fn drop_missing_masters(content: &[String], available: &Plugins) -> Vec<String> {
    let mut content = content.to_vec();
    loop {
        let present: HashSet<String> = content.iter().map(|c| c.to_lowercase()).collect();
        let mut broken: IndexMap<String, Vec<String>> = IndexMap::new();
        for name in &content {
            let Some(path) = available.get(&name.to_lowercase()) else { continue };
            let missing: Vec<String> =
                plugin_masters(path).into_iter().filter(|m| !present.contains(&m.to_lowercase())).collect();
            if !missing.is_empty() {
                broken.insert(name.clone(), missing);
            }
        }
        if broken.is_empty() {
            return content;
        }
        for (name, missing) in &broken {
            log::warn!("skipping {name}: missing master {} (not installed or not enabled)", missing.join(", "));
        }
        content.retain(|c| !broken.contains_key(c));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testutil::dir;
    use crate::testutil::touch;
    use rstest::rstest;
    use tempfile::TempDir;

    pub(crate) fn tes3(masters: &[&str]) -> Vec<u8> {
        let mut subs = Vec::new();
        for m in masters {
            subs.extend(b"MAST");
            subs.extend(u32::try_from(m.len() + 1).unwrap().to_le_bytes());
            subs.extend(m.as_bytes());
            subs.push(0);
            subs.extend(b"DATA");
            subs.extend(8u32.to_le_bytes());
            subs.extend([0u8; 8]);
        }
        let mut out = b"TES3".to_vec();
        for word in [u32::try_from(subs.len()).unwrap(), 0, 0] {
            out.extend(word.to_le_bytes());
        }
        out.extend(subs);
        out
    }

    pub(crate) fn record(tag: &[u8], subs: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (t, d) in subs {
            body.extend(*t);
            body.extend(u32::try_from(d.len()).unwrap().to_le_bytes());
            body.extend(*d);
        }
        let mut out = tag.to_vec();
        for word in [u32::try_from(body.len()).unwrap(), 0, 0] {
            out.extend(word.to_le_bytes());
        }
        out.extend(body);
        out
    }

    pub(crate) fn stat(id: &str, model: &str) -> Vec<u8> {
        let (id, model) = (format!("{id}\0"), format!("{model}\0"));
        record(b"STAT", &[(b"NAME", id.as_bytes()), (b"MODL", model.as_bytes())])
    }

    pub(crate) fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    #[rstest]
    fn plugins_by_name_later_directory_wins(dir: TempDir) {
        let t = dir.path();
        touch(&t.join("a/Same.esp"), b"x");
        let second = touch(&t.join("b/same.ESP"), b"x");
        touch(&t.join("a/readme.txt"), b"x");
        let found = plugins_by_name(&[t.join("a"), t.join("b"), t.join("missing")]);
        assert_eq!(found.into_iter().collect::<Vec<_>>(), vec![("same.esp".to_string(), second)]);
    }

    #[rstest]
    fn groundcover_detection(dir: TempDir) {
        let cell = record(b"CELL", &[(b"NAME", b"\0"), (b"DATA", &[0u8; 12])]);
        let gmst = record(b"GMST", &[(b"NAME", b"x\0")]);
        let cut = stat("g", "grass\\g.nif");
        let cases: Vec<(&str, Vec<u8>, bool)> = vec![
            (
                "Grass.esp",
                cat(&[tes3(&[]), stat("rem_g1", "grass\\Rem\\g1.nif"), cell.clone(), stat("rem_g2", "Grass/g2.nif")]),
                true,
            ),
            (
                "Rock.esp",
                cat(&[tes3(&[]), stat("rem_g1", "grass\\g1.nif"), stat("rock", "x\\rock.nif"), cell.clone()]),
                false,
            ),
            ("Quest.esp", cat(&[tes3(&["Morrowind.esm"]), gmst, stat("g", "grass\\g.nif")]), false),
            ("Cells.esp", cat(&[tes3(&[]), cell]), false),
            ("Cut.esp", cat(&[tes3(&[]), cut[..cut.len() - 3].to_vec()]), false),
            ("Lua.omwscripts", b"GLOBAL: x.lua".to_vec(), false),
        ];
        for (name, data, expected) in cases {
            assert_eq!(is_groundcover_plugin(&touch(&dir.path().join(name), &data)), expected, "{name}");
        }
    }

    #[rstest]
    fn masters_read_and_missing_ones_dropped_transitively(dir: TempDir) {
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("Morrowind.esm", tes3(&[])),
            ("A.esp", tes3(&["Morrowind.esm"])),
            ("B.esp", tes3(&["Morrowind.esm", "Absent.esm"])),
            ("C.esp", tes3(&["B.esp"])),
            ("junk.esp", b"x".to_vec()),
        ];
        let mut available = Plugins::new();
        for (name, data) in &files {
            available.insert(name.to_lowercase(), touch(&dir.path().join(name), data));
        }
        assert_eq!(plugin_masters(&available["b.esp"]), ["Morrowind.esm", "Absent.esm"]);
        assert_eq!(plugin_masters(&available["junk.esp"]), [] as [String; 0]);
        let names: Vec<String> = files.iter().map(|(n, _)| n.to_string()).collect();
        let (kept, _) = crate::util::capture_logs(|| drop_missing_masters(&names, &available));
        assert_eq!(kept, ["Morrowind.esm", "A.esp", "junk.esp"]);
    }

    #[rstest]
    fn lua_records_found_through_masters(dir: TempDir) {
        let lua = touch(&dir.path().join("lua.esp"), &cat(&[tes3(&["Morrowind.esm"]), b"LUAL".to_vec()]));
        let dep = touch(&dir.path().join("dep.esp"), &tes3(&["lua.esp"]));
        let other = touch(&dir.path().join("other.esp"), &tes3(&["Morrowind.esm"]));
        let available: Plugins = [("lua.esp", &lua), ("dep.esp", &dep), ("other.esp", &other)]
            .map(|(k, p)| (k.to_string(), p.clone()))
            .into_iter()
            .collect();
        let results: Vec<bool> =
            [&lua, &dep, &other].map(|p| needs_lua_records(p, &available, &mut HashSet::new())).to_vec();
        assert_eq!(results, [true, true, false]);
    }
}
