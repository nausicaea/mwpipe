//! Minimal Nexus Mods client. This table shows which API is used for each task:
//!
//!   collection lookup   GraphQL v2   v3 can only create and edit collections. It has no read endpoint
//!   mod file downloads  REST v3      GET /games/{game}/mod-file-versions/{id}/download-link
//!                                    (marked Experimental; if it causes an error, use v1)
//!   Premium check       REST v1      /users/validate.json, v3 has no user endpoint
//!   mod lookup          REST v3      GET /games/{game}/mods/{id} and /games/{game}/mod-file-versions/{id}
//!   publishing          REST v3      /uploads, /uploads/{id}/finalise, /collections[/{id}/revisions]
//!
//! Nexus gives download links to Premium accounts only. Because of this, mwpipe needs Premium.
//! The code sends the API key only to api.nexusmods.com. It never sends the key to the CDN hosts that serve the files.

pub(crate) mod http;
mod ids;
mod manifest;
#[cfg(test)]
mod tests;

use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::archives::DEFAULT_LIMIT;
use crate::bail;
use crate::json::{Id, items, lenient, number, text, truthy};
use crate::util::{Context, Error, Result, UrlParts, file_name, md5sum, redact};

#[cfg(test)]
pub use http::Response;
use http::{Body, download, put_presigned};
pub use http::{Http, Request, UreqHttp, filename_from_url, get_json};
pub use ids::{FileId, ModId};
pub use manifest::{V3Location, V3Manifest, V3Mod, V3Source};

pub const API_HOST: &str = "api.nexusmods.com";
pub const API_ROOT: &str = "https://api.nexusmods.com";
const MULTIPART_LIMIT: u64 = 100 * 1024 * 1024; // larger files need the multipart upload API

fn api_v1() -> String {
    format!("{API_ROOT}/v1")
}

fn api_v3() -> String {
    format!("{API_ROOT}/v3")
}

fn graphql_url() -> String {
    format!("{API_ROOT}/v2/graphql")
}

pub fn user_agent() -> String {
    format!("mwpipe/{}", env!("CARGO_PKG_VERSION"))
}

// -- collection references --------------------------------------------------------------------------

/// A reference to a collection: game, slug and optional revision number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionRef {
    pub game: String,
    pub slug: String,
    pub revision: Option<u64>,
}

static COLLECTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:nxm://|https://(?:www\.|next\.)?nexusmods\.com/(?:games/)?)([a-z0-9]+)/collections/([a-z0-9]+)(?:/revisions/([0-9]+))?",
    )
    .unwrap()
});
static SLUG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^([a-z0-9]+)(?:@([0-9]+))?$").unwrap());

/// Accept an https URL, an nxm:// URL or a bare `slug[@revision]`.
pub fn parse_collection_ref(text: &str, default_game: &str) -> Result<CollectionRef> {
    let text = text.trim();
    let number = |m: Option<regex::Match>| m.and_then(|m| m.as_str().parse().ok());
    if let Some(m) = COLLECTION_RE.captures(text) {
        let revision = number(m.get(3)).or_else(|| {
            // also accept ?revision=N on web URLs
            UrlParts::split(text)
                .query_param("revision")
                .filter(|r| r.chars().all(|c| c.is_ascii_digit()))
                .and_then(|r| r.parse().ok())
        });
        return Ok(CollectionRef { game: m[1].to_lowercase(), slug: m[2].to_lowercase(), revision });
    }
    if let Some(m) = SLUG_RE.captures(text) {
        return Ok(CollectionRef {
            game: default_game.to_string(),
            slug: m[1].to_lowercase(),
            revision: number(m.get(2)),
        });
    }
    bail!("This is not a Nexus collection URL, nxm link or slug: {text:?}")
}

/// The archive of a collection revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionArchive {
    pub url: String,
    pub revision: u64,
    pub collection_name: String,
}

/// What `collection_info` finds about a collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollectionInfo {
    pub id: String,
    pub name: Option<String>,
    pub slug: String,
    pub game: String,
    pub revision: Option<u64>,
}

// -- API answers ------------------------------------------------------------------------------------

/// The account of the API key (v1 /users/validate.json).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct User {
    #[serde(default, deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub user_id: Option<Id>,
    #[serde(default, deserialize_with = "truthy")]
    pub is_premium: bool,
}

/// A mod page (v3 /games/{game}/mods/{id}).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ModPage {
    #[serde(default, deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub author: Option<String>,
    #[serde(default, deserialize_with = "truthy")]
    pub adult_content: bool,
    /// The primary main file that passed the security scan.
    #[serde(default, deserialize_with = "lenient")]
    pub main_file_version: Option<MainFile>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MainFile {
    #[serde(default, deserialize_with = "ids::file_id")]
    pub game_scoped_id: Option<FileId>,
}

/// A mod file version (v3 /games/{game}/mod-file-versions/{id}).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileVersion {
    #[serde(default, deserialize_with = "text")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "number")]
    pub size_in_bytes: Option<u64>,
}

/// A file of a mod (v1 /games/{game}/mods/{id}/files.json).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ModFile {
    #[serde(default, deserialize_with = "ids::file_id")]
    pub file_id: Option<FileId>,
    #[serde(default, deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub file_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub category_name: Option<String>,
    #[serde(default, deserialize_with = "number")]
    pub uploaded_timestamp: Option<u64>,
    /// A JSON list of the files in the archive, on file-metadata.nexusmods.com (no key needed).
    #[serde(default, deserialize_with = "text")]
    pub content_preview_link: Option<String>,
}

/// The collection or revision that the v3 API created.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct CreatedCollection {
    #[serde(default, deserialize_with = "lenient")]
    pub id: Option<Id>,
    #[serde(default, deserialize_with = "lenient")]
    pub slug: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub revision_number: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    pub revision_status: Option<String>,
}

/// A GraphQL answer.
#[derive(Debug, Deserialize)]
struct GraphQl<T> {
    data: Option<T>,
    #[serde(default, deserialize_with = "items")]
    errors: Vec<GraphQlError>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    #[serde(default, deserialize_with = "text")]
    message: Option<String>,
}

impl<T> GraphQl<T> {
    fn error(&self) -> Option<String> {
        self.errors.first().map(|e| e.message.clone().unwrap_or_else(|| "None".to_string()))
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevisionData {
    #[serde(default, deserialize_with = "lenient")]
    collection_revision: Option<Revision>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Revision {
    #[serde(default, deserialize_with = "lenient")]
    revision_number: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    download_link: String,
    #[serde(default, deserialize_with = "lenient")]
    collection: Option<CollectionNode>,
}

#[derive(Debug, Default, Deserialize)]
struct CollectionNode {
    #[serde(default, deserialize_with = "lenient")]
    id: Option<Id>,
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    slug: String,
    #[serde(default, deserialize_with = "lenient")]
    game: Option<GameNode>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GameNode {
    #[serde(default, deserialize_with = "lenient")]
    domain_name: String,
}

/// A download mirror (v1) or a link of the collection archive.
#[derive(Debug, Default, Deserialize)]
struct Mirror {
    #[serde(rename = "URI", default, deserialize_with = "lenient")]
    uri: String,
}

#[derive(Debug, Default, Deserialize)]
struct ArchiveLinks {
    #[serde(default, deserialize_with = "items")]
    download_links: Vec<Mirror>,
    #[serde(default, deserialize_with = "lenient")]
    download_link: Option<Mirror>,
}

/// The `data` of a v3 answer.
#[derive(Debug, Default, Deserialize)]
#[serde(bound(deserialize = "T: DeserializeOwned + Default"))]
struct Data<T> {
    #[serde(default, deserialize_with = "lenient")]
    data: T,
}

#[derive(Debug, Default, Deserialize)]
struct Links {
    #[serde(default, deserialize_with = "items")]
    links: Vec<Link>,
}

#[derive(Debug, Default, Deserialize)]
struct Link {
    #[serde(default, deserialize_with = "lenient")]
    url: String,
}

#[derive(Debug, Default, Deserialize)]
struct ModFiles {
    #[serde(default, deserialize_with = "items")]
    files: Vec<ModFile>,
}

#[derive(Debug, Default, Deserialize)]
struct Named {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct UploadState {
    #[serde(default, deserialize_with = "lenient")]
    id: Option<Id>,
    #[serde(default, deserialize_with = "lenient")]
    presigned_url: String,
    #[serde(default, deserialize_with = "lenient")]
    state: Option<String>,
}

/// The data of a new collection or revision (the body of v3 /collections).
#[derive(Debug, Clone, Serialize)]
pub struct CollectionData {
    pub adult_content: bool,
    pub collection_manifest: V3Manifest,
    pub collection_schema_id: u64,
}

// -- the API ----------------------------------------------------------------------------------------

/// The Nexus operations that mwpipe uses. `NexusClient` is the real implementation; tests use fakes.
pub trait Nexus {
    fn user(&self) -> Result<User>;

    fn require_premium(&self) -> Result<()> {
        let user = self.user()?;
        if !user.is_premium {
            bail!(
                "Nexus account {} is not Premium. The API only hands out download links to Premium accounts.",
                user.name.as_deref().unwrap_or("None")
            );
        }
        Ok(())
    }

    /// Find the archive of a collection revision.
    fn collection_archive(&self, reference: &CollectionRef) -> Result<CollectionArchive>;

    /// Find a collection by its slug (and revision).
    fn collection_info(&self, reference: &CollectionRef) -> Result<CollectionInfo>;

    /// The name of one of your collections (by numeric ID), or None if the API does not give it.
    fn collection_name(&self, game: &str, collection_id: &str) -> Option<String>;

    /// The signed CDN URL for one mod file (the link expires after four hours).
    fn file_url(&self, game: &str, mod_id: ModId, file_id: FileId) -> Result<String>;

    fn mod_info(&self, game: &str, mod_id: ModId) -> Result<ModPage>;

    fn file_version(&self, game: &str, file_id: FileId) -> Result<FileVersion>;

    /// The files of the mod. Empty if the API does not give them.
    fn mod_files(&self, game: &str, mod_id: ModId) -> Vec<ModFile>;

    /// Upload a file for a collection. Return the upload ID.
    fn upload_file(&self, path: &Path, filename: &str) -> Result<String>;

    /// Create a new collection, or a new revision of `collection_id`. Both start as a draft revision.
    fn create_collection(
        &self,
        upload_id: &str,
        collection_data: &CollectionData,
        collection_id: Option<&str>,
    ) -> Result<CreatedCollection>;

    /// Download a file (not from the API: no key is sent). Verify its MD5 if the MD5 is known.
    fn download(&self, url: &str, dest: &Path, md5: Option<&str>) -> Result<PathBuf>;
}

/// Client for the Nexus APIs. It sends the API key only to api.nexusmods.com.
pub struct NexusClient {
    api_key: String,
    download_limit: u64,  // bytes: the maximum size of one download
    user: OnceCell<User>, // the answer of the first user() call
    http: Box<dyn Http>,
    sleep: fn(Duration),
}

impl NexusClient {
    pub fn new(api_key: &str) -> Self {
        Self::with_http(api_key, Box::new(UreqHttp::new()))
    }

    pub fn with_http(api_key: &str, http: Box<dyn Http>) -> Self {
        NexusClient {
            api_key: api_key.to_string(),
            download_limit: DEFAULT_LIMIT,
            user: OnceCell::new(),
            http,
            sleep: std::thread::sleep,
        }
    }

    /// Set the maximum size of one download, in bytes (default: the default extract limit).
    pub fn with_download_limit(mut self, limit: u64) -> Self {
        self.download_limit = limit;
        self
    }

    /// Call the API and parse the answer.
    fn api_as<T: DeserializeOwned>(&self, url: &str, body: Option<&Value>, method: Option<&str>) -> Result<T> {
        let answer = self.api(url, body, method)?;
        T::deserialize(answer).map_err(|err| Error::new(format!("{}: unexpected answer: {err}", redact(url))))
    }

    /// Call the API. Return the JSON answer, or an error with the HTTP status.
    pub fn api(&self, url: &str, body: Option<&Value>, method: Option<&str>) -> Result<Value> {
        self.api_retries(url, body, method, 3)
    }

    fn api_retries(&self, url: &str, body: Option<&Value>, method: Option<&str>, retries: u32) -> Result<Value> {
        if UrlParts::split(url).hostname() != API_HOST {
            bail!("The code does not send the API key to {}", redact(url));
        }
        let version = env!("CARGO_PKG_VERSION");
        let mut headers: Vec<(String, String)> = [
            ("apikey", self.api_key.as_str()),
            ("accept", "application/json"),
            ("user-agent", &user_agent()),
            ("application-name", "mwpipe"),
            ("application-version", version),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        if body.is_some() {
            headers.push(("content-type".into(), "application/json".into()));
        }
        let method = method.unwrap_or(if body.is_some() { "POST" } else { "GET" });
        for attempt in 0..retries {
            let request = Request {
                method: method.to_string(),
                url: url.to_string(),
                headers: headers.clone(),
                body: body.map_or(Body::Empty, |b| Body::Bytes(b.to_string().into_bytes())),
                timeout: Duration::from_secs(60),
            };
            let response = self.http.send(request)?;
            let status = response.status;
            let raw = response.read_all()?;
            if status < 300 {
                let text = String::from_utf8_lossy(&raw);
                if text.trim().is_empty() {
                    return Ok(json!({}));
                }
                return serde_json::from_str(&text)
                    .map_err(|err| Error::new(format!("{}: invalid JSON: {err}", redact(url))));
            }
            let detail: String = String::from_utf8_lossy(&raw).chars().take(1500).collect();
            match status {
                429 if attempt + 1 < retries => {
                    (self.sleep)(Duration::from_secs(30 * u64::from(attempt + 1)));
                    continue;
                }
                401 => return Err(Error::api("Nexus rejected the API key (401).", 401)),
                403 => {
                    return Err(Error::api(
                        format!(
                            "Nexus refused the request (403): not Premium, or the file is quarantined or under moderation. {detail}"
                        ),
                        403,
                    ));
                }
                _ => return Err(Error::api(format!("Nexus API error {status} for {}: {detail}", redact(url)), status)),
            }
        }
        Err(Error::api("The Nexus rate limit is exceeded. Try again later.", 429))
    }

    /// PUT a file to a presigned storage URL. The code does not send the API key here (this is intentional).
    ///
    /// Content-Disposition and Content-MD5 are part of the URL signature. They must be the same as the
    /// values that you gave when you created the upload session.
    pub fn put_presigned(&self, url: &str, path: &Path, filename: &str, md5_hex: &str) -> Result<()> {
        put_presigned(self.http.as_ref(), url, path, filename, md5_hex)
    }
}

impl Nexus for NexusClient {
    fn user(&self) -> Result<User> {
        if let Some(user) = self.user.get() {
            return Ok(user.clone());
        }
        let user: User = self.api_as(&format!("{}/users/validate.json", api_v1()), None, None)?;
        Ok(self.user.get_or_init(|| user).clone())
    }

    fn collection_archive(&self, reference: &CollectionRef) -> Result<CollectionArchive> {
        let query = "query Rev($slug: String!, $revision: Int, $adult: Boolean) { \
                     collectionRevision(slug: $slug, revision: $revision, viewAdultContent: $adult) \
                     { revisionNumber downloadLink collection { name } } }";
        let variables = json!({"slug": reference.slug, "revision": reference.revision, "adult": true});
        let result: GraphQl<RevisionData> =
            self.api_as(&graphql_url(), Some(&json!({"query": query, "variables": variables})), None)?;
        if let Some(error) = result.error() {
            bail!("The collection lookup failed: {error}");
        }
        let rev = result.data.and_then(|d| d.collection_revision).unwrap_or_default();
        let link = &rev.download_link;
        let link_url = if link.contains("://") {
            link.to_string()
        } else {
            format!("{API_ROOT}/{}", link.trim_start_matches('/'))
        };
        let links: ArchiveLinks = self.api_as(&link_url, None, None)?;
        let first = links.download_links.into_iter().next().or(links.download_link).filter(|m| !m.uri.is_empty());
        let Some(mirror) = first else {
            bail!("Nexus gave no download link for the collection archive.");
        };
        Ok(CollectionArchive {
            url: mirror.uri,
            revision: rev.revision_number.unwrap_or(0),
            collection_name: rev.collection.and_then(|c| c.name).unwrap_or_default(),
        })
    }

    fn collection_info(&self, reference: &CollectionRef) -> Result<CollectionInfo> {
        let query = "query Info($slug: String!, $revision: Int, $adult: Boolean) { \
                     collectionRevision(slug: $slug, revision: $revision, viewAdultContent: $adult) \
                     { revisionNumber collection { id name slug game { domainName } } } }";
        let variables = json!({"slug": reference.slug, "revision": reference.revision, "adult": true});
        let result: GraphQl<RevisionData> =
            self.api_as(&graphql_url(), Some(&json!({"query": query, "variables": variables})), None)?;
        let error = result.error();
        let rev = result.data.and_then(|d| d.collection_revision);
        let found = rev.and_then(|r| {
            let coll = r.collection.filter(|c| c.id.as_ref().is_some_and(Id::is_set))?;
            Some((r.revision_number, coll))
        });
        let (Some((revision, coll)), None) = (found, &error) else {
            let detail = error.unwrap_or_else(|| "no such collection".to_string());
            let what = match reference.revision {
                Some(r) if r > 0 => format!("{} revision {r}", reference.slug),
                _ => reference.slug.clone(),
            };
            bail!("Cannot find collection {what} on Nexus: {detail}");
        };
        let or = |own: String, fallback: &str| if own.is_empty() { fallback.to_string() } else { own };
        Ok(CollectionInfo {
            id: Id::show(coll.id.as_ref()),
            name: coll.name,
            slug: or(coll.slug, &reference.slug),
            game: or(coll.game.unwrap_or_default().domain_name, &reference.game),
            revision,
        })
    }

    /// The code tries only the v3 collection resource. The v3 specification has no read endpoint,
    /// so this can return None. Then mwpipe uses the name that it recorded.
    fn collection_name(&self, _game: &str, collection_id: &str) -> Option<String> {
        let id = collection_id.trim();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let answer = self.api(&format!("{}/collections/{id}", api_v3()), None, None).ok()?;
        // the name is in "data", or at the top level
        let data = Data::<Named>::deserialize(&answer).unwrap_or_default().data;
        data.name.or_else(|| Named::deserialize(&answer).ok()?.name)
    }

    fn file_url(&self, game: &str, mod_id: ModId, file_id: FileId) -> Result<String> {
        let v3: Result<Data<Links>> =
            self.api_as(&format!("{}/games/{game}/mod-file-versions/{file_id}/download-link", api_v3()), None, None);
        let err = match v3 {
            Ok(answer) => match answer.data.links.into_iter().next() {
                Some(link) => return Ok(link.url), // the user's preferred CDN comes first
                None => Error::api(format!("no v3 download links for file {file_id}"), 404),
            },
            Err(err) => err,
        };
        let status = err.status().unwrap_or(0);
        if !matches!(status, 404 | 410) && status < 500 {
            return Err(err); // authentication and permission problems: the v1 endpoint fails in the same way
        }
        log::warn!("v3 download-link failed for file {file_id} ({err}); trying v1");
        let answer = self.api(
            &format!("{}/games/{game}/mods/{mod_id}/files/{file_id}/download_link.json", api_v1()),
            None,
            None,
        )?;
        let mirrors: Vec<Mirror> = items(answer).unwrap_or_default();
        match mirrors.into_iter().next() {
            Some(mirror) => Ok(mirror.uri),
            None => bail!("There are no download mirrors for mod {mod_id} file {file_id}."),
        }
    }

    fn mod_info(&self, game: &str, mod_id: ModId) -> Result<ModPage> {
        Ok(self.api_as::<Data<ModPage>>(&format!("{}/games/{game}/mods/{mod_id}", api_v3()), None, None)?.data)
    }

    fn file_version(&self, game: &str, file_id: FileId) -> Result<FileVersion> {
        let url = format!("{}/games/{game}/mod-file-versions/{file_id}", api_v3());
        Ok(self.api_as::<Data<FileVersion>>(&url, None, None)?.data)
    }

    fn mod_files(&self, game: &str, mod_id: ModId) -> Vec<ModFile> {
        let url = format!("{}/games/{game}/mods/{mod_id}/files.json", api_v1());
        self.api(&url, None, None).ok().and_then(|answer| ModFiles::deserialize(answer).ok()).unwrap_or_default().files
    }

    /// Create a single-part upload session, PUT to the presigned URL, then finalise.
    fn upload_file(&self, path: &Path, filename: &str) -> Result<String> {
        let size = fs::metadata(path).ctx(path)?.len();
        if size >= MULTIPART_LIMIT {
            bail!(
                "{} is {} MiB. The code supports only single-part uploads (smaller than 100 MiB).",
                file_name(path),
                size >> 20
            );
        }
        let digest = md5sum(path)?;
        let body = json!({"size_bytes": size, "filename": filename, "md5": digest});
        let session = self.api_as::<Data<UploadState>>(&format!("{}/uploads", api_v3()), Some(&body), None)?.data;
        let id = Id::show(session.id.as_ref());
        self.put_presigned(&session.presigned_url, path, filename, &digest)?;
        let state_of = |answer: Data<UploadState>| answer.data.state.unwrap_or_else(|| "None".to_string());
        let finalise = format!("{}/uploads/{id}/finalise", api_v3());
        let mut state = state_of(self.api_as(&finalise, Some(&json!({})), Some("POST"))?);
        for _ in 0..30 {
            if state == "available" {
                return Ok(id);
            }
            (self.sleep)(Duration::from_secs(2));
            state = state_of(self.api_as(&format!("{}/uploads/{id}", api_v3()), None, None)?);
        }
        bail!("Upload {id} is still {state:?} after 60 s. Try again later.")
    }

    fn create_collection(
        &self,
        upload_id: &str,
        collection_data: &CollectionData,
        collection_id: Option<&str>,
    ) -> Result<CreatedCollection> {
        let url = match collection_id {
            Some(id) => format!("{}/collections/{id}/revisions", api_v3()),
            None => format!("{}/collections", api_v3()),
        };
        let body = json!({"upload_id": upload_id, "collection_data": collection_data});
        Ok(self.api_as::<Data<CreatedCollection>>(&url, Some(&body), Some("POST"))?.data)
    }

    fn download(&self, url: &str, dest: &Path, md5: Option<&str>) -> Result<PathBuf> {
        download(self.http.as_ref(), url, dest, md5, self.download_limit)
    }
}
