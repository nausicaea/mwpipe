//! `import-momw`: change a mod list of Modding-OpenMW.com (MOMW) into an mwpipe mod list.
//!
//! The source is the JSON that umo and momw-configurator also read:
//!
//!   /api/lists                       the names of the lists
//!   /api/lists/<list>                the mods in list order: Nexus file names, archive folders, data paths, actions
//!   /api/cfg-generator/<list>        the openmw.cfg of the list: the load order
//!
//! MOMW names most Nexus files by their display name, not by file ID. The import pins each file: it takes the
//! newest current Nexus file with that name. A data path of MOMW is `<archive folder>/<folder in the archive>`.
//! The import changes it to a `+ url | folder` line. If several archives of a mod share an archive folder, the
//! content preview of each Nexus file tells which archive has the folder.
//!
//! Archives that are not on Nexus come from one of these:
//!
//!   download_info.direct_download    a URL
//!   dl_url "/files/..."              a copy on modding-openmw.com
//!   <name>.gitlab.io pages           the newest generic package of the GitLab project modding-openmw/<name>
//!
//! The JSON is untrusted. The import refuses paths with "..", and texts that would change the meaning of a
//! mod list line.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::bail;
use crate::install::{ARCHIVE_EXTS, ASSET_DIRS, PLUGIN_EXTS};
use crate::json::{items, lenient, number, text, texts, truthy};
use crate::modlist::parse_entry;
use crate::nexus::{FileId, Http, ModFile, ModId, Nexus, get_json};
use crate::util::{Result, UrlParts, norm_rel, split_ext};

pub const MOMW_URL: &str = "https://modding-openmw.com";
const GITLAB_API: &str = "https://gitlab.com/api/v4/projects/modding-openmw%2F";
const BROWSER_ONLY: &[&str] = &["mega.nz", "www.mega.nz"];
const ARCHIVE_SUFFIXES: &[&str] = &[".zip", ".7z", ".rar"];
/// A MOMW action with a longer text is shortened in the log (the mod list has the full text).
const ACTION_LOG_LIMIT: usize = 300;
const JSON_LIMIT: u64 = 64 << 20;
const PREVIEW_HOST_SUFFIX: &str = ".nexusmods.com";
const OLD_CATEGORIES: &[&str] = &["OLD_VERSION", "ARCHIVED", "REMOVED"];

static GITLAB_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    // A part cannot start with "." or "-" (no "..").
    Regex::new(
        r"^https://modding-openmw\.gitlab\.io/([A-Za-z0-9_][A-Za-z0-9_.-]*)(?:/([A-Za-z0-9_][A-Za-z0-9_.-]*))?/?$",
    )
    .unwrap()
});
static COMMENT_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|\s)#").unwrap());
static LIST_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,99}$").unwrap());

// -- the MOMW JSON ------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize)]
struct MomwMod {
    #[serde(default, deserialize_with = "text")]
    name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    url: Option<String>,
    #[serde(default, deserialize_with = "text")]
    slug: Option<String>,
    #[serde(default, deserialize_with = "text")]
    dl_url: Option<String>,
    #[serde(default, deserialize_with = "items")]
    download_info: Vec<Download>,
    #[serde(default, deserialize_with = "texts")]
    data_paths: Vec<String>,
    #[serde(default, deserialize_with = "text")]
    usage_notes: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Download {
    #[serde(default, deserialize_with = "text")]
    direct_download: Option<String>,
    #[serde(default, deserialize_with = "text")]
    file_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    extract_to: Option<String>,
    #[serde(default, deserialize_with = "number")]
    nexus_file_id: Option<u64>,
    #[serde(default, deserialize_with = "truthy")]
    pinned: bool,
    #[serde(default, deserialize_with = "lenient")]
    actions: Vec<Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CfgGenerator {
    #[serde(default, deserialize_with = "lenient")]
    openmw_cfg: BTreeMap<String, Value>,
}

impl CfgGenerator {
    /// The values of the `key=` lines in one section ("content files", "groundcover files", ...).
    fn values(&self, section: &str, key: &str) -> Vec<String> {
        let prefix = format!("{key}=");
        let text = self.openmw_cfg.get(section).and_then(Value::as_str).unwrap_or_default();
        text.lines().filter_map(|l| l.trim().strip_prefix(&prefix)).map(|v| v.trim().to_string()).collect()
    }
}

// -- names and texts ----------------------------------------------------------------------------------

/// The list name of a list name or a list URL (https://modding-openmw.com/lists/<list>/).
pub fn list_name(text: &str) -> Result<String> {
    let text = text.trim();
    let name = if text.contains("://") {
        let parts = UrlParts::split(text);
        let segments: Vec<&str> = parts.path.split('/').filter(|s| !s.is_empty()).collect();
        match segments.as_slice() {
            ["lists", name, ..] => name.to_string(),
            _ => bail!("This is not the URL of a Modding-OpenMW.com list: {text}"),
        }
    } else {
        text.to_string()
    };
    if !LIST_NAME.is_match(&name) {
        bail!("Not a Modding-OpenMW.com list name: {name:?} (for example: i-heart-vanilla)");
    }
    Ok(name)
}

/// A text from the JSON on one comment line: no control characters.
fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_string()
}

/// Return the text if it can stand in a mod list line without a change of meaning, or else None.
/// A `#` at the start or after white space starts a comment in a mod list.
fn safe_part(text: &str, forbidden: &[char]) -> Option<String> {
    let text = text.trim();
    let bad = text.is_empty()
        || text.chars().any(|c| c.is_control() || forbidden.contains(&c))
        || COMMENT_START.is_match(text);
    (!bad).then(|| text.to_string())
}

/// A data path or archive folder, with "/" separators. None if it has a ".." component.
fn clean_path(path: &str) -> Option<String> {
    let path = norm_rel(path);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    (!parts.contains(&"..")).then(|| parts.join("/"))
}

/// True if `path` is `dir` or is in `dir` (both from `clean_path`). An empty `dir` is the root: it has all paths.
fn is_in(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}

/// Percent-encode the characters of a URL path that cannot stand in a URL or in a mod list line. A `%` with two
/// hex digits after it is already encoded and stays.
fn encode_path(path: &str) -> String {
    let bytes = path.as_bytes();
    let mut out = String::new();
    for (n, &byte) in bytes.iter().enumerate() {
        let encoded = byte == b'%' && bytes.get(n + 1..n + 3).is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit));
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => out.push(byte as char),
            b'%' if encoded => out.push('%'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The URL with an encoded path (see `encode_path`). Nexus gives preview links with spaces in the file name.
fn encode_url(url: &str) -> String {
    match url.split_once("://").and_then(|(scheme, rest)| rest.find('/').map(|n| (scheme, rest.split_at(n)))) {
        Some((scheme, (host, path))) => format!("{scheme}://{host}{}", encode_path(path)),
        None => url.to_string(),
    }
}

/// A generic package of GitLab (the `packages` and `package_files` APIs).
#[derive(Debug, Clone, Default, Deserialize)]
struct Package {
    #[serde(default, deserialize_with = "number")]
    id: Option<u64>,
    #[serde(default, deserialize_with = "text")]
    version: Option<String>,
    #[serde(default, deserialize_with = "text")]
    file_name: Option<String>,
}

// -- Nexus files --------------------------------------------------------------------------------------

/// The newest current file of the mod with this display name (case is ignored). Older files only if there are
/// no current files with the name.
fn pick_file<'a>(files: &'a [ModFile], name: &str) -> (Option<&'a ModFile>, usize) {
    let named: Vec<&ModFile> = files
        .iter()
        .filter(|f| {
            f.file_id.is_some() && f.name.as_deref().is_some_and(|n| n.trim().eq_ignore_ascii_case(name.trim()))
        })
        .collect();
    let is_old = |f: &&ModFile| f.category_name.as_deref().is_some_and(|c| OLD_CATEGORIES.contains(&c));
    let current: Vec<&ModFile> = named.iter().copied().filter(|f| !is_old(f)).collect();
    let pool = if current.is_empty() { named } else { current };
    let count = pool.len();
    (pool.into_iter().max_by_key(|f| (f.uploaded_timestamp, f.file_id)), count)
}

/// What a content preview tells: the folders in the archive, and if its root looks like a data folder.
#[derive(Debug, Clone, Default)]
struct Preview {
    folders: HashSet<String>, // lower case, "/" separators
    data_root: bool,
}

impl Preview {
    fn parse(value: &Value) -> Self {
        let mut preview = Preview::default();
        let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
        while let Some((node, depth)) = stack.pop() {
            for child in node.get("children").and_then(Value::as_array).into_iter().flatten() {
                let path = child.get("path").and_then(Value::as_str).map(norm_rel).unwrap_or_default();
                let is_dir = child.get("type").and_then(Value::as_str) == Some("directory");
                let name = path.rsplit('/').next().unwrap_or_default().to_lowercase();
                if depth == 0 {
                    let ext = split_ext(&name).1;
                    let data_file = PLUGIN_EXTS.contains(&ext) || ARCHIVE_EXTS.contains(&ext);
                    if (is_dir && ASSET_DIRS.contains(&name.as_str())) || (!is_dir && data_file) {
                        preview.data_root = true;
                    }
                }
                if is_dir && !path.is_empty() {
                    preview.folders.insert(path.to_lowercase());
                    if depth < 64 {
                        stack.push((child, depth + 1));
                    }
                }
            }
        }
        preview
    }

    fn has(&self, folder: &str) -> bool {
        if folder == "." { self.data_root } else { self.folders.contains(&folder.to_lowercase()) }
    }
}

// -- the import ---------------------------------------------------------------------------------------

/// One archive of a MOMW mod after resolution.
struct Archive {
    line: Option<String>, // the URL line of the mod list; None if the archive cannot be downloaded
    extract_to: String,
    preview_link: Option<String>,
    folders: Vec<String>,
    unused: bool, // no data path of the list is in the archive folder: OpenMW does not load it
}

/// The file list of a mod, or the error text of the Nexus API.
type FileList = std::result::Result<Vec<ModFile>, String>;

struct Importer<'a> {
    http: &'a dyn Http,
    client: &'a dyn Nexus,
    files: RefCell<HashMap<(String, ModId), FileList>>,
    previews: RefCell<HashMap<String, Option<Preview>>>,
    missing_previews: Cell<usize>, // Nexus files without a content preview (HTTP 404)
    problems: RefCell<Vec<String>>,
}

impl Importer<'_> {
    /// Write a problem to the log and keep it for the summary. Return the comment line for the mod list.
    fn problem(&self, mod_name: &str, text: String) -> String {
        self.problem_with_detail(mod_name, text.clone(), text)
    }

    /// As `problem`, but the log gets a short text and the mod list the full text.
    fn problem_with_detail(&self, mod_name: &str, short: String, full: String) -> String {
        let short = one_line(&short);
        log::warn!("{mod_name}: {short}");
        self.problems.borrow_mut().push(format!("{mod_name}: {short}"));
        format!("# ! {}", one_line(&full))
    }

    /// The file list of a mod, or the error of the Nexus API (for example, the rate limit).
    fn mod_files(&self, game: &str, mod_id: ModId) -> FileList {
        let key = (game.to_string(), mod_id);
        let get = || self.client.mod_files(game, mod_id).map_err(|err| one_line(&err.to_string()));
        self.files.borrow_mut().entry(key).or_insert_with(get).clone()
    }

    fn preview(&self, link: &str) -> Option<Preview> {
        if let Some(found) = self.previews.borrow().get(link) {
            return found.clone();
        }
        let host = UrlParts::split(link).hostname();
        let preview = if host.ends_with(PREVIEW_HOST_SUFFIX) {
            match get_json::<Value>(self.http, &encode_url(link), JSON_LIMIT) {
                Ok(value) => Some(Preview::parse(&value)),
                // Nexus has no content preview for many older files.
                Err(err) if err.status() == Some(404) => {
                    log::debug!("no content preview: {err}");
                    self.missing_previews.set(self.missing_previews.get() + 1);
                    None
                }
                Err(err) => {
                    log::warn!("content preview not read: {err}");
                    None
                }
            }
        } else {
            log::warn!("content preview ignored, it is not on nexusmods.com: {}", one_line(link));
            None
        };
        self.previews.borrow_mut().insert(link.to_string(), preview.clone());
        preview
    }

    /// The download URL of the newest package of a modding-openmw.gitlab.io page. `variant` selects a package by
    /// the start of its version (the second part of the page path).
    fn gitlab_package(&self, project: &str, variant: Option<&str>) -> Result<String> {
        let packages: Vec<Package> =
            get_json(self.http, &format!("{GITLAB_API}{project}/packages?sort=desc&per_page=100"), JSON_LIMIT)?;
        let package = packages
            .iter()
            .find(|p| variant.is_none_or(|v| p.version.as_deref().is_some_and(|ver| ver.starts_with(v))));
        let Some(id) = package.and_then(|p| p.id) else {
            bail!(
                "GitLab project modding-openmw/{project} has no package{}",
                variant.map(|v| format!(" {v}")).unwrap_or_default()
            );
        };
        let files: Vec<Package> =
            get_json(self.http, &format!("{GITLAB_API}{project}/packages/{id}/package_files"), JSON_LIMIT)?;
        let is_archive = |f: &&Package| {
            f.file_name.as_deref().is_some_and(|n| ARCHIVE_SUFFIXES.contains(&split_ext(&n.to_lowercase()).1))
        };
        match files.iter().find(is_archive).and_then(|f| f.id) {
            Some(file_id) => {
                Ok(format!("https://gitlab.com/modding-openmw/{project}/-/package_files/{file_id}/download"))
            }
            None => bail!("package {id} of modding-openmw/{project} has no archive"),
        }
    }

    /// Resolve one archive: its URL line, or a problem comment.
    fn archive(&self, module: &MomwMod, name: &str, download: &Download, notes: &mut Vec<String>) -> Archive {
        let url = module.url.as_deref().unwrap_or_default();
        let extract_to = download.extract_to.as_deref().and_then(clean_path).unwrap_or_default();
        let mut archive = Archive { line: None, extract_to, preview_link: None, folders: Vec::new(), unused: false };
        if let Some(direct) = &download.direct_download {
            let parts = UrlParts::split(direct);
            match safe_part(direct, &[' ']).filter(|_| parts.scheme == "https") {
                _ if BROWSER_ONLY.contains(&parts.hostname().as_str()) => notes.push(
                    self.problem(name, format!("{} needs a browser; download it manually: {direct}", parts.hostname())),
                ),
                Some(direct) => archive.line = Some(direct),
                None => notes.push(self.problem(name, format!("the download is not an HTTPS URL: {direct}"))),
            }
            return archive;
        }
        if let Some(path) = module.dl_url.as_deref().filter(|p| p.starts_with('/') && !p.starts_with("//")) {
            match clean_path(path) {
                Some(path) => archive.line = Some(format!("{MOMW_URL}/{}", encode_path(&path))),
                None => notes.push(self.problem(name, format!("download path refused: {path}"))),
            }
            return archive;
        }
        if let Some(page) = GITLAB_PAGE.captures(url) {
            match self.gitlab_package(&page[1], page.get(2).map(|m| m.as_str())) {
                Ok(line) => archive.line = Some(line),
                Err(err) => notes.push(self.problem(name, format!("{err}; download it manually: {url}"))),
            }
            return archive;
        }
        let Some(entry) = parse_entry(url).ok().filter(|e| e.is_nexus()) else {
            notes.push(self.problem(name, format!("no download link; download it manually: {url}")));
            return archive;
        };
        let (game, mod_id) = (entry.game.clone().unwrap_or_default(), entry.mod_id.unwrap_or_default());
        let files = self.mod_files(&game, mod_id);
        let file = match (download.nexus_file_id.map(FileId), download.file_name.as_deref()) {
            (Some(file_id), _) => {
                if let Err(err) = &files {
                    log::warn!("{name}: Nexus file list not read, so the content preview is not known: {err}");
                }
                let listed = files.as_deref().unwrap_or_default().iter().find(|f| f.file_id == Some(file_id));
                // the file list can be incomplete: keep the ID of MOMW
                Some(listed.cloned().unwrap_or(ModFile { file_id: Some(file_id), ..ModFile::default() }))
            }
            (None, Some(file_name)) => {
                let files = match &files {
                    Ok(files) => files,
                    Err(err) => {
                        let text = format!("Nexus file list not read, so the file {file_name:?} is not known: {err}");
                        notes.push(self.problem(name, format!("{text}; {url}")));
                        return archive;
                    }
                };
                let (file, count) = pick_file(files, file_name);
                if count > 1 {
                    log::info!("{name}: {count} current Nexus files are named {file_name:?}; using the newest");
                }
                file.cloned()
            }
            (None, None) => None,
        };
        let Some(file_id) = file.as_ref().and_then(|f| f.file_id) else {
            let wanted = download.file_name.as_deref().unwrap_or("?");
            notes.push(self.problem(name, format!("no file named {wanted:?} on Nexus: {url}")));
            return archive;
        };
        if download.pinned && download.nexus_file_id.is_none() {
            log::info!("{name}: MOMW pins {:?}, but gives no file ID", download.file_name.as_deref().unwrap_or("?"));
        }
        archive.line = Some(format!("https://www.nexusmods.com/{game}/mods/{mod_id}?file_id={file_id}"));
        archive.preview_link = file.and_then(|f| f.content_preview_link);
        archive
    }

    /// Give each data path of the mod to the archives that have it.
    fn assign(&self, name: &str, data_paths: &[String], archives: &mut [Archive], notes: &mut Vec<String>) {
        for raw in data_paths {
            let Some(path) = clean_path(raw) else {
                notes.push(self.problem(name, format!("data path refused (it leaves its folder): {raw}")));
                continue;
            };
            // the longest archive folder that contains the data path
            let owner = archives
                .iter()
                .filter(|a| is_in(&path, &a.extract_to))
                .map(|a| a.extract_to.clone())
                .max_by_key(String::len);
            let Some(owner) = owner else {
                notes.push(self.problem(name, format!("data path is not in an archive folder: {raw}")));
                continue;
            };
            let folder = path.strip_prefix(&owner).unwrap_or_default().trim_start_matches('/').to_string();
            let folder = if folder.is_empty() { ".".to_string() } else { folder };
            if safe_part(&folder, &['|', '>']).is_none() {
                notes.push(self.problem(name, format!("data path cannot be written as a '+' line: {raw}")));
                continue;
            }
            let group: Vec<usize> = (0..archives.len())
                .filter(|&i| archives[i].extract_to == owner && archives[i].line.is_some())
                .collect();
            // The data path is the shared folder itself, and no other data path is in it: each archive gives its root.
            let only_root = folder == "."
                && !data_paths.iter().filter_map(|p| clean_path(p)).any(|p| p != owner && is_in(&p, &owner));
            let targets: Vec<usize> = match group.as_slice() {
                [] => continue, // the archive has a problem already
                [one] => vec![*one],
                several if only_root => several.to_vec(),
                several => several
                    .iter()
                    .copied()
                    .filter(|&i| {
                        archives[i]
                            .preview_link
                            .as_deref()
                            .and_then(|l| self.preview(l))
                            .is_some_and(|p| p.has(&folder))
                    })
                    .collect(),
            };
            if targets.is_empty() {
                let has_preview =
                    group.iter().any(|&i| archives[i].preview_link.as_deref().and_then(|l| self.preview(l)).is_some());
                let text = if has_preview {
                    format!("no archive preview shows the data path {raw}")
                } else {
                    format!("no archive has a content preview, so the data path is not assigned: {raw}")
                };
                notes.push(self.problem(name, text));
            }
            for i in targets {
                archives[i].folders.push(folder.clone());
            }
        }
        if !data_paths.is_empty() {
            // An archive folder that no data path touches: MOMW downloads the archive, but OpenMW does not load it.
            let paths: Vec<String> = data_paths.iter().filter_map(|p| clean_path(p)).collect();
            for archive in archives.iter_mut().filter(|a| a.line.is_some()) {
                let dir = &archive.extract_to;
                archive.unused = !paths.iter().any(|p| is_in(p, dir) || is_in(dir, p));
                if archive.unused {
                    log::info!("{name}: the list does not use {}", archive.line.as_deref().unwrap_or_default());
                }
            }
            for archive in archives.iter().filter(|a| a.line.is_some() && a.folders.is_empty() && !a.unused) {
                let line = archive.line.as_deref().unwrap_or_default();
                notes.push(
                    self.problem(name, format!("no data path uses {line}; mwpipe will find its data folders itself")),
                );
            }
        }
    }

    /// The lines of one MOMW mod.
    fn mod_lines(&self, module: &MomwMod) -> Vec<String> {
        let name = one_line(module.name.as_deref().unwrap_or("unnamed mod"));
        let page = module
            .slug
            .as_deref()
            .filter(|s| LIST_NAME.is_match(s))
            .map(|s| format!(" ({MOMW_URL}/mods/{s}/)"))
            .unwrap_or_default();
        let mut lines = vec![format!("# == {name}{page}")];
        let mut notes = Vec::new();
        let mut archives: Vec<Archive> =
            module.download_info.iter().map(|d| self.archive(module, &name, d, &mut notes)).collect();
        self.assign(&name, &module.data_paths, &mut archives, &mut notes);
        for archive in &archives {
            let Some(line) = &archive.line else { continue };
            if archive.unused {
                lines.push(format!("# The list does not use this archive: {line}"));
                continue;
            }
            lines.push(line.clone());
            lines.extend(archive.folders.iter().map(|f| format!("+ {line} | {f}")));
        }
        for download in &module.download_info {
            for action in &download.actions {
                let full = format!("MOMW action not applied: {}", serde_json::to_string(action).unwrap_or_default());
                let short = match action.get("paths").and_then(Value::as_array) {
                    Some(paths) if full.len() > ACTION_LOG_LIMIT => {
                        let kind = action.get("action").and_then(Value::as_str).unwrap_or("?");
                        format!("MOMW action not applied: {kind} {} paths (the mod list has them all)", paths.len())
                    }
                    _ => full.clone(),
                };
                notes.push(self.problem_with_detail(&name, short, full));
            }
        }
        if module.usage_notes.as_deref().is_some_and(|n| !n.trim().is_empty()) && !page.is_empty() {
            notes.push("# Read the usage notes on the mod page of Modding-OpenMW.com.".to_string());
        }
        lines.extend(notes);
        lines
    }
}

/// The lines of the load order: one `=` line for each plugin of the cfg generator.
fn load_order_lines(cfg: &CfgGenerator, importer: &Importer) -> Vec<String> {
    let mut lines = vec!["# == Load order (from the openmw.cfg generator of Modding-OpenMW.com)".to_string()];
    for plugin in cfg.values("content files", "content") {
        match safe_part(&plugin, &['/', '\\']) {
            Some(plugin) => lines.push(format!("= {plugin}")),
            None => lines.push(importer.problem("load order", format!("plugin name refused: {plugin}"))),
        }
    }
    let groundcover = cfg.values("groundcover files", "groundcover");
    if !groundcover.is_empty() {
        lines.push("# Groundcover plugins of the list. mwpipe finds groundcover plugins itself:".to_string());
        lines.extend(groundcover.iter().map(|g| format!("#   {}", one_line(g))));
    }
    let fallbacks = cfg.values("fallback values", "fallback").len();
    if fallbacks > 0 {
        lines.push(format!(
            "# The list sets {fallbacks} fallback= values. mwpipe does not import them. Put the values that you \
             need in config/overrides.json (\"fallback\")."
        ));
    }
    lines
}

/// Get a MOMW list and change it into the text of an mwpipe mod list.
///
/// `list` is a list name (i-heart-vanilla) or a list URL. `http` gets the MOMW JSON and the content previews
/// (without the API key). `client` gets the Nexus file lists.
pub fn import_list(http: &dyn Http, client: &dyn Nexus, list: &str) -> Result<String> {
    let name = list_name(list)?;
    let mods: Vec<MomwMod> = match get_json(http, &format!("{MOMW_URL}/api/lists/{name}"), JSON_LIMIT) {
        Ok(mods) => mods,
        Err(err) => {
            let known: Vec<String> = get_json(http, &format!("{MOMW_URL}/api/lists"), JSON_LIMIT).unwrap_or_default();
            if known.is_empty() || known.contains(&name) {
                return Err(err);
            }
            bail!("Modding-OpenMW.com has no list {name:?}. The lists are: {}", known.join(", "));
        }
    };
    let cfg: CfgGenerator = get_json(http, &format!("{MOMW_URL}/api/cfg-generator/{name}"), JSON_LIMIT)?;
    let importer = Importer {
        http,
        client,
        files: RefCell::new(HashMap::new()),
        previews: RefCell::new(HashMap::new()),
        missing_previews: Cell::new(0),
        problems: RefCell::new(Vec::new()),
    };
    let mut body = Vec::new();
    let mut skipped = 0;
    for module in &mods {
        let url = module.url.as_deref().unwrap_or_default();
        if !url.starts_with("https://") || module.data_paths.is_empty() {
            skipped += 1; // a page of the website, or a step without files ("Buy and Install Morrowind")
            continue;
        }
        if module.download_info.is_empty() {
            let mod_name = one_line(module.name.as_deref().unwrap_or("unnamed mod"));
            body.push(importer.problem(&mod_name, format!("no download information; install it manually: {url}")));
            body.push(String::new());
            continue;
        }
        body.extend(importer.mod_lines(module));
        body.push(String::new());
    }
    body.extend(load_order_lines(&cfg, &importer));
    let problems = importer.problems.borrow().len();
    let mut head = vec![
        format!("# Modding-OpenMW.com list {name:?}: {MOMW_URL}/lists/{name}/"),
        "# Made by `mwpipe import-momw`. Modding-OpenMW.com does not pin the mod versions. The ?file_id= values"
            .to_string(),
        "# are the newest Nexus files with the names of the list at the time of the import. To update the list,"
            .to_string(),
        "# import it again and compare the result with git diff.".to_string(),
    ];
    if skipped > 0 {
        head.push(format!(
            "# {skipped} entries of the list are not mods (for example, website pages). They are not here."
        ));
    }
    if problems > 0 {
        head.push(format!("# {problems} problems. Search for '# !' and correct these lines manually."));
    }
    head.push(String::new());
    let missing = importer.missing_previews.get();
    if missing > 0 {
        log::info!("Nexus has no content preview for {missing} files; the data paths of their mods are not certain");
    }
    log::info!("imported {} mods of the list {name}; {problems} problems", mods.len() - skipped);
    Ok(head.into_iter().chain(body).collect::<Vec<_>>().join("\n") + "\n")
}

#[cfg(test)]
mod tests;
