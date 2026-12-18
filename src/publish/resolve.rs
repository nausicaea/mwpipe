//! Resolve the mod list entries on Nexus and download their archives.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{GENERIC_SEGMENTS, ListedMod, MAGIC_SUFFIX};
use crate::bail;
use crate::downloads::DownloadCache;
use crate::modlist::{ModEntry, Pick, PickTarget};
use crate::nexus::{FileId, ModFile, ModId, Nexus, filename_from_url};
use crate::util::{
    Context, Error, Result, UrlParts, ext_lower, file_name, file_stem, load_json_or_default, save_json, unquote,
};

/// A readable name for a URL that is not Nexus: the project in a GitLab or GitHub path, or else the file stem.
pub fn direct_name(url: &str) -> String {
    let parts = UrlParts::split(url);
    let segments: Vec<String> = parts.path.split('/').filter(|s| !s.is_empty()).map(unquote).collect();
    if let Some(index) = segments.iter().position(|s| s == "-").filter(|i| *i > 0) {
        return segments[index - 1].clone();
    }
    if let Some(last) = segments.last().filter(|s| !GENERIC_SEGMENTS.contains(&s.as_str())) {
        return file_stem(Path::new(last));
    }
    let host = parts.hostname();
    if host.is_empty() { "download".to_string() } else { host }
}

/// Write a hint if a line has no file_id, the code used the primary file, and the mod has other current files.
fn file_choices_hint(client: &dyn Nexus, entry: &ModEntry, mod_name: &str, picked: FileId) {
    let (game, mod_id) = (entry.game.as_deref().unwrap_or(""), entry.mod_id.unwrap_or_default());
    let files: Vec<ModFile> = client
        .mod_files(game, mod_id)
        .into_iter()
        .filter(|f| matches!(f.category_name.as_deref(), Some("MAIN" | "OPTIONAL")) && f.file_id.is_some())
        .collect();
    if files.len() < 2 {
        return;
    }
    let display = |f: &ModFile| f.name.clone().or_else(|| f.file_name.clone()).unwrap_or_else(|| "file".to_string());
    let names: Vec<String> = files.iter().map(display).collect();
    // files that share a display name are told apart by their file name or version
    let label = |f: &ModFile| {
        let mut name = display(f);
        if names.iter().filter(|n| **n == name).count() > 1
            && let Some(extra) = f.file_name.clone().or_else(|| f.version.clone()).filter(|e| *e != name)
        {
            name = format!("{name} [{extra}]");
        }
        format!("{name} ({})", f.file_id.unwrap_or_default())
    };
    let primary = files.iter().find(|f| f.file_id == Some(picked)).map_or_else(|| picked.to_string(), label);
    let mut shown = files.iter().take(6).map(label).collect::<Vec<_>>().join(", ");
    if files.len() > 6 {
        let _ = write!(shown, ", and {} more", files.len() - 6);
    }
    log::info!(
        "{mod_name} (mod {mod_id}): no file_id given, using the primary file {primary}; the mod offers {} files: {shown}. \
         Add ?file_id=N to select one or more files.",
        files.len()
    );
}

fn resolve_one(client: &dyn Nexus, entry: &ModEntry) -> Result<ListedMod> {
    let game = entry.game.as_deref().unwrap_or("");
    let page = client.mod_info(game, entry.mod_id.unwrap_or_default())?;
    let name = page.name.clone().unwrap_or_else(|| format!("mod {}", entry.mod_id.unwrap_or_default()));
    let file_id = if let Some(file_id) = entry.file_id {
        file_id
    } else {
        let Some(file_id) = page.main_file_version.as_ref().and_then(|m| m.game_scoped_id) else {
            bail!("it has no main file that you can download (no file passed the security scan)");
        };
        file_choices_hint(client, entry, &name, file_id);
        file_id
    };
    let version = client.file_version(game, file_id)?;
    let mut module =
        ListedMod::new(entry.clone(), name, version.version.or(page.version).unwrap_or_else(|| "unknown".to_string()));
    module.author = page.author;
    module.adult = page.adult_content;
    module.file_id = Some(file_id);
    module.size = version.size_in_bytes;
    log::info!("resolved {} {} (file {file_id})", module.name, module.version);
    Ok(module)
}

pub fn resolve(client: &dyn Nexus, entries: &[ModEntry], allow_missing: bool) -> Result<Vec<ListedMod>> {
    let mut mods = Vec::new();
    let mut problems = Vec::new();
    for entry in entries {
        if !entry.is_nexus() {
            mods.push(ListedMod::new(entry.clone(), direct_name(&entry.url), "unknown".to_string()));
            continue;
        }
        match resolve_one(client, entry) {
            Ok(module) => mods.push(module),
            Err(err) => problems.push(format!("- {}: {err}", entry.url)), // includes API errors (404, 403, 451 for adult mods, ...)
        }
    }
    if !problems.is_empty() {
        let report = format!("Could not resolve:\n{}", problems.join("\n"));
        if !allow_missing {
            bail!("{report}\nCorrect the list, or use --allow-missing to omit these mods.");
        }
        log::warn!("{report}\nleaving them out");
    }
    Ok(mods)
}

/// Direct downloads often end in '/download'. Give the archive its real name.
fn sniff_suffix(path: &Path) -> Result<PathBuf> {
    let mut head = Vec::new();
    fs::File::open(path).ctx(path)?.take(8).read_to_end(&mut head).ctx(path)?;
    for (magic, suffix) in MAGIC_SUFFIX {
        if head.starts_with(magic) {
            let renamed = path.with_file_name(format!("{}{suffix}", file_name(path)));
            fs::rename(path, &renamed).ctx(path)?;
            return Ok(renamed);
        }
    }
    Ok(path.to_path_buf())
}

/// The first of `names` that is in the downloads directory already (with the correct size, if the size is known).
fn existing(downloads: &Path, names: &[String], size: Option<u64>) -> Option<PathBuf> {
    names
        .iter()
        .map(|n| downloads.join(n))
        .find(|p| p.is_file() && size.is_none_or(|s| fs::metadata(p).is_ok_and(|m| m.len() == s)))
}

/// Earlier downloads of a direct URL: `<stem>` or `<stem>.<suffix>` (the code finds the suffix later).
fn direct_candidates(downloads: &Path, stem: &str) -> Vec<String> {
    let mut names: Vec<String> = crate::util::sorted_dir(downloads)
        .into_iter()
        .filter(|f| f.is_file())
        .map(|f| file_name(&f))
        .filter(|n| ext_lower(Path::new(n)) != "part" && (n == stem || n.starts_with(&format!("{stem}."))))
        .collect();
    names.sort();
    names
}

/// A file of the downloads cache in the archive index (cache/archives.json).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ArchiveRecord {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub md5: String,
}

/// Set `archive` and `md5` for every mod. Download only the files that are not in the downloads cache.
///
/// The index (mod to file) is in the cache directory. All collections use it. If the index is
/// missing or old, the code adopts the files in the downloads directory by name and size. If a new
/// download is identical to an existing file, the code merges it into that file.
pub fn fetch_archives(
    cache: &mut DownloadCache,
    client: &dyn Nexus,
    mods: &mut [ListedMod],
    index_file: &Path,
    legacy_index: Option<&Path>,
) -> Result<()> {
    let mut index: BTreeMap<String, ArchiveRecord> = match legacy_index {
        Some(legacy) => load_json_or_default(legacy)?,
        None => BTreeMap::new(),
    };
    index.extend(load_json_or_default::<BTreeMap<String, ArchiveRecord>>(index_file)?);
    let downloads = cache.dir().to_path_buf();
    for module in mods.iter_mut() {
        let key = module.cache_key();
        if let Some((path, md5)) = cached_archive(cache, index.get(&key), &downloads)? {
            module.archive = Some(path);
            module.md5 = Some(md5);
            continue;
        }
        let source = match (module.entry.mod_id, module.file_id) {
            (Some(mod_id), Some(file_id)) => nexus_source(client, module, mod_id, file_id, &downloads)?,
            _ => direct_source(module, &downloads),
        };
        let dest = match source.found {
            Some(found) => {
                log::info!("already downloaded: {}", file_name(&found));
                found
            }
            None => download(cache, client, &source, module.entry.is_nexus(), &downloads)?,
        };
        let md5 = cache.md5(&dest)?;
        index.insert(key, ArchiveRecord { file: file_name(&dest), md5: md5.clone() });
        module.archive = Some(dest);
        module.md5 = Some(md5);
        save_json(index_file, &index)?;
    }
    Ok(())
}

/// The archive of an earlier run, if the file is still in the downloads directory with the same MD5.
fn cached_archive(
    cache: &mut DownloadCache,
    record: Option<&ArchiveRecord>,
    downloads: &Path,
) -> Result<Option<(PathBuf, String)>> {
    let Some(record) = record.filter(|r| !r.file.is_empty()) else { return Ok(None) };
    let path = downloads.join(&record.file);
    if !path.is_file() {
        return Ok(None);
    }
    let digest = cache.md5(&path)?;
    Ok((digest == record.md5).then_some((path, digest)))
}

/// Where to get the archive of a mod: the URL, the file name in the downloads directory, and the file if it is
/// already there.
#[derive(Debug, PartialEq)]
struct Source {
    url: String,
    name: String,
    found: Option<PathBuf>,
}

/// The source of a Nexus file: the download URL of the API (needs Premium), and its file name.
fn nexus_source(
    client: &dyn Nexus,
    module: &ListedMod,
    mod_id: ModId,
    file_id: FileId,
    downloads: &Path,
) -> Result<Source> {
    client.require_premium()?;
    let url = client.file_url(module.entry.game.as_deref().unwrap_or(""), mod_id, file_id)?;
    let name = filename_from_url(&url, &format!("{mod_id}-{file_id}.archive"));
    let prefixed = format!("{mod_id}-{file_id}-{name}"); // older versions renamed on a name clash
    let found = existing(downloads, &[name.clone(), prefixed.clone()], module.size);
    let name = if found.is_none() && downloads.join(&name).exists() { prefixed } else { name }; // same name, other content: keep both
    Ok(Source { url, name, found })
}

/// The source of a direct link: the name of the mod, with the first number of the URL path if it has one.
fn direct_source(module: &ListedMod, downloads: &Path) -> Source {
    let url = module.entry.url.clone();
    let parts = UrlParts::split(&url);
    let id = parts.path.split('/').find(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()));
    let name = match id {
        Some(id) => format!("{}-{id}", module.name),
        None => module.name.clone(),
    };
    let found = direct_candidates(downloads, &name).first().map(|n| downloads.join(n));
    Source { url, name, found }
}

/// Download the archive. A direct link gets the file type from its contents. If the downloads directory has the
/// same bytes under another name, keep only one copy.
fn download(
    cache: &mut DownloadCache,
    client: &dyn Nexus,
    source: &Source,
    is_nexus: bool,
    downloads: &Path,
) -> Result<PathBuf> {
    let mut dest = downloads.join(&source.name);
    client.download(&source.url, &dest, None)?;
    if !is_nexus {
        dest = sniff_suffix(&dest)?;
    }
    Ok(match cache.dedupe(Some(&dest))?.into_iter().next() {
        Some(duplicate) => duplicate.kept,
        None => dest,
    })
}

/// Give each `+` line to the file that it names. This needs the resolved file IDs. A list line without
/// file_id means the primary file of the mod.
pub fn apply_picks(picks: &[Pick], mods: &mut [ListedMod]) -> Result<()> {
    let mut problems = Vec::new();
    for pick in picks {
        let found =
            mods.iter_mut().find(|m| pick.applies_to(m.entry.game.as_deref(), m.entry.mod_id, m.file_id, &m.entry.url));
        let Some(found) = found else {
            let r = &pick.reference;
            let ids: Vec<String> = mods
                .iter()
                .filter(|m| r.is_nexus() && (&m.entry.game, m.entry.mod_id) == (&r.game, r.mod_id))
                .map(|m| m.file_id.map_or_else(|| "no file ID".to_string(), |f| f.to_string()))
                .collect();
            if ids.is_empty() {
                log::warn!("line {}: '+' of a mod that is not in the collection is ignored: {}", pick.line, r.url);
            } else {
                // the mod is there, but not that file
                let file = r.file_id.map_or_else(|| "the file".to_string(), |f| format!("file {f}"));
                problems.push(format!(
                    "line {}: {file} of that mod is not in the list (it has {}): {}",
                    pick.line,
                    ids.join(", "),
                    r.url
                ));
            }
            continue;
        };
        match &pick.target {
            PickTarget::Folder(folder) => found.data.push(folder.clone()),
            PickTarget::Fomod(option) => found.fomod.push(option.clone()),
        }
    }
    if !problems.is_empty() {
        return Err(Error::new(format!("Invalid mod list:\n  {}", problems.join("\n  "))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::number_in_the_path("https://gitlab.example/g/proj/-/package_files/77/download", "Thing-77")]
    #[case::no_number("https://example.org/files/thing.zip", "Thing")]
    fn a_direct_link_gets_the_name_of_the_mod(#[case] url: &str, #[case] expected: &str) {
        let entry = ModEntry { url: url.into(), game: None, mod_id: None, file_id: None };
        let module = ListedMod::new(entry, "Thing".into(), "1".into());
        let source = direct_source(&module, Path::new("/nonexistent/downloads"));
        assert_eq!(source, Source { url: url.into(), name: expected.into(), found: None });
    }
}
