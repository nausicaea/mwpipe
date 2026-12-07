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

use std::cell::OnceCell;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine;
use md5::{Digest, Md5};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bail;
use crate::json::{Id, items, lenient, number, text, truthy};
use crate::util::{Context, Error, Result, UrlParts, file_name, hex, md5sum, quote, unquote};

pub const API_HOST: &str = "api.nexusmods.com";
pub const API_ROOT: &str = "https://api.nexusmods.com";
const MULTIPART_LIMIT: u64 = 100 * 1024 * 1024; // larger files need the multipart upload API
const MAX_REDIRECTS: usize = 10;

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

// -- HTTP -------------------------------------------------------------------------------------------

/// The body of a request.
pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    File(PathBuf),
}

/// One HTTP request. Header names are in lower case.
pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    pub timeout: Duration,
}

/// The response to a request. A status of 400 or more is a response, not an error.
pub struct Response {
    pub status: u16,
    pub body: Box<dyn Read>,
}

impl Response {
    pub fn read_all(mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.body.read_to_end(&mut out)?;
        Ok(out)
    }
}

/// Sends one request. Every HTTP request of mwpipe goes through an `Http`, which follows the redirect rules
/// of `redirect`. Tests replace it.
pub trait Http {
    fn send(&self, request: Request) -> Result<Response>;
}

/// Where to go after a redirect, and with which headers.
///
/// Follow a redirect only to HTTPS. Send the API key again only to api.nexusmods.com.
pub fn redirect(url: &str, location: &str, headers: &[(String, String)]) -> Result<(String, Vec<(String, String)>)> {
    let base = UrlParts::split(url);
    let target = if location.contains("://") {
        location.to_string()
    } else if location.starts_with("//") {
        format!("{}:{location}", base.scheme)
    } else if location.starts_with('/') {
        format!("{}://{}{location}", base.scheme, base.netloc)
    } else {
        let dir = base.path.rsplit_once('/').map_or("", |(d, _)| d);
        format!("{}://{}{dir}/{location}", base.scheme, base.netloc)
    };
    let parts = UrlParts::split(&target);
    if parts.scheme != "https" {
        bail!("The code does not follow a redirect that is not HTTPS: {target}");
    }
    let keep_key = parts.hostname() == API_HOST;
    let headers = headers.iter().filter(|(name, _)| keep_key || name != "apikey").cloned().collect();
    Ok((target, headers))
}

/// The real HTTP client (ureq with rustls and the certificates of the system).
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub fn new() -> Self {
        // aws-lc-rs prefers the post-quantum hybrid key exchange X25519MLKEM768.
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let config = ureq::Agent::config_builder()
            .max_redirects(0) // `send` follows redirects itself, with the rules of `redirect`
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            .tls_config(tls)
            .build();
        UreqHttp { agent: config.into() }
    }

    fn send_once(&self, request: &Request) -> Result<ureq::http::Response<ureq::Body>> {
        let mut builder = ureq::http::Request::builder().method(request.method.as_str()).uri(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let failed = |err: &dyn std::fmt::Display| Error::new(format!("{}: {err}", request.url));
        let result = match &request.body {
            Body::Empty => self.run(builder.body(()).map_err(|e| failed(&e))?, request.timeout),
            Body::Bytes(bytes) => self.run(builder.body(bytes.clone()).map_err(|e| failed(&e))?, request.timeout),
            Body::File(path) => {
                let file = fs::File::open(path).ctx(path)?;
                let body = ureq::SendBody::from_owned_reader(file);
                self.run(builder.body(body).map_err(|e| failed(&e))?, request.timeout)
            }
        };
        result.map_err(|e| failed(&e))
    }

    fn run<B: ureq::AsSendBody>(
        &self,
        request: ureq::http::Request<B>,
        timeout: Duration,
    ) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let request = self.agent.configure_request(request).timeout_recv_response(Some(timeout)).build();
        self.agent.run(request)
    }
}

impl Default for UreqHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl Http for UreqHttp {
    fn send(&self, mut request: Request) -> Result<Response> {
        for _ in 0..=MAX_REDIRECTS {
            let response = self.send_once(&request)?;
            let status = response.status().as_u16();
            let location = response.headers().get("location").and_then(|l| l.to_str().ok()).map(String::from);
            let method = request.method.as_str();
            // urllib's rules: GET follows every redirect; POST follows 301-303 as a GET without a body.
            let follow = matches!(status, 301 | 302 | 303 | 307 | 308) && method == "GET"
                || matches!(status, 301..=303) && method == "POST";
            match location.filter(|_| follow) {
                Some(location) => {
                    let (url, headers) = redirect(&request.url, &location, &request.headers)?;
                    request = Request {
                        method: "GET".into(),
                        url,
                        headers: headers.into_iter().filter(|(n, _)| n != "content-type").collect(),
                        body: Body::Empty,
                        timeout: request.timeout,
                    };
                }
                None => return Ok(Response { status, body: Box::new(response.into_body().into_reader()) }),
            }
        }
        bail!("Too many redirects: {}", request.url)
    }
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
    #[serde(default, deserialize_with = "number")]
    pub game_scoped_id: Option<u64>,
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
    #[serde(default, deserialize_with = "number")]
    pub file_id: Option<u64>,
    #[serde(default, deserialize_with = "text")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub file_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub category_name: Option<String>,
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
    pub collection_manifest: crate::publish::V3Manifest,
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
    fn file_url(&self, game: &str, mod_id: u64, file_id: u64) -> Result<String>;

    fn mod_info(&self, game: &str, mod_id: u64) -> Result<ModPage>;

    fn file_version(&self, game: &str, file_id: u64) -> Result<FileVersion>;

    /// The files of the mod. Empty if the API does not give them.
    fn mod_files(&self, game: &str, mod_id: u64) -> Vec<ModFile>;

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
    user: OnceCell<User>, // the answer of the first user() call
    http: Box<dyn Http>,
    sleep: fn(Duration),
}

impl NexusClient {
    pub fn new(api_key: &str) -> Self {
        Self::with_http(api_key, Box::new(UreqHttp::new()))
    }

    pub fn with_http(api_key: &str, http: Box<dyn Http>) -> Self {
        NexusClient { api_key: api_key.to_string(), user: OnceCell::new(), http, sleep: std::thread::sleep }
    }

    /// Call the API and parse the answer.
    fn api_as<T: DeserializeOwned>(&self, url: &str, body: Option<&Value>, method: Option<&str>) -> Result<T> {
        let answer = self.api(url, body, method)?;
        T::deserialize(answer).map_err(|err| Error::new(format!("{url}: unexpected answer: {err}")))
    }

    /// Call the API. Return the JSON answer, or an error with the HTTP status.
    pub fn api(&self, url: &str, body: Option<&Value>, method: Option<&str>) -> Result<Value> {
        self.api_retries(url, body, method, 3)
    }

    fn api_retries(&self, url: &str, body: Option<&Value>, method: Option<&str>, retries: u32) -> Result<Value> {
        if UrlParts::split(url).hostname() != API_HOST {
            bail!("The code does not send the API key to {url}");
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
                return serde_json::from_str(&text).map_err(|err| Error::new(format!("{url}: invalid JSON: {err}")));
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
                _ => return Err(Error::api(format!("Nexus API error {status} for {url}: {detail}"), status)),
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

pub fn put_presigned(http: &dyn Http, url: &str, path: &Path, filename: &str, md5_hex: &str) -> Result<()> {
    if UrlParts::split(url).scheme != "https" {
        bail!("The code does not use an upload URL that is not HTTPS.");
    }
    let quoted = filename.replace(['\\', '"'], "_");
    let digest: Vec<u8> =
        (0..md5_hex.len() / 2).filter_map(|i| u8::from_str_radix(&md5_hex[2 * i..2 * i + 2], 16).ok()).collect();
    let size = fs::metadata(path).ctx(path)?.len();
    let headers = vec![
        ("user-agent".to_string(), user_agent()),
        ("content-type".to_string(), "application/octet-stream".to_string()),
        ("content-length".to_string(), size.to_string()),
        ("content-disposition".to_string(), format!("attachment; filename=\"{quoted}\"")),
        ("content-md5".to_string(), base64::engine::general_purpose::STANDARD.encode(digest)),
    ];
    let request = Request {
        method: "PUT".into(),
        url: url.to_string(),
        headers,
        body: Body::File(path.to_path_buf()),
        timeout: Duration::from_secs(300),
    };
    let response = http.send(request)?;
    let status = response.status;
    let body = response.read_all()?;
    if status >= 400 {
        let detail: String = String::from_utf8_lossy(&body).chars().take(300).collect();
        bail!("Upload to storage failed ({status}): {detail}");
    }
    Ok(())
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

    fn file_url(&self, game: &str, mod_id: u64, file_id: u64) -> Result<String> {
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

    fn mod_info(&self, game: &str, mod_id: u64) -> Result<ModPage> {
        Ok(self.api_as::<Data<ModPage>>(&format!("{}/games/{game}/mods/{mod_id}", api_v3()), None, None)?.data)
    }

    fn file_version(&self, game: &str, file_id: u64) -> Result<FileVersion> {
        let url = format!("{}/games/{game}/mod-file-versions/{file_id}", api_v3());
        Ok(self.api_as::<Data<FileVersion>>(&url, None, None)?.data)
    }

    fn mod_files(&self, game: &str, mod_id: u64) -> Vec<ModFile> {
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
        download(self.http.as_ref(), url, dest, md5)
    }
}

// -- downloads --------------------------------------------------------------------------------------

/// Percent-encode the characters (for example, spaces) that CDNs leave raw in file names. Parts that are encoded
/// already stay the same.
pub fn encode_url(url: &str) -> String {
    let mut parts = UrlParts::split(url);
    parts.path = quote(&parts.path, "/%:@+,;=~!$&'()*");
    parts.query = quote(&parts.query, "=&%+:/,;@");
    parts.join()
}

/// Stream `url` to `dest` atomically. Verify its MD5 if the MD5 is known.
///
/// The code checks only the MD5, because the collection format does not give the unit of its file sizes.
pub fn download(http: &dyn Http, url: &str, dest: &Path, md5: Option<&str>) -> Result<PathBuf> {
    if UrlParts::split(url).scheme != "https" {
        bail!("The code does not use a download that is not HTTPS: {url}");
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).ctx(parent)?;
    }
    let tmp = dest.with_file_name(format!("{}.part", file_name(dest)));
    let mut digest = Md5::new();
    let mut fetch = || -> std::result::Result<(), String> {
        let request = Request {
            method: "GET".into(),
            url: encode_url(url),
            headers: vec![("user-agent".into(), user_agent())],
            body: Body::Empty,
            timeout: Duration::from_secs(120),
        };
        let mut response = http.send(request).map_err(|e| e.to_string())?;
        if response.status >= 400 {
            return Err(format!("HTTP Error {}", response.status));
        }
        let mut out = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = response.body.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        }
        Ok(())
    };
    if let Err(err) = fetch() {
        let _ = fs::remove_file(&tmp);
        bail!("Download of {} failed: {err}", file_name(dest));
    }
    if let Some(md5) = md5.filter(|m| !m.is_empty())
        && hex(&digest.finalize()) != md5.to_lowercase()
    {
        let _ = fs::remove_file(&tmp);
        bail!("{}: MD5 mismatch. The download is corrupted or the file changed upstream", file_name(dest));
    }
    fs::rename(&tmp, dest).ctx(dest)?;
    log::info!("downloaded {}", file_name(dest));
    Ok(dest.to_path_buf())
}

pub fn filename_from_url(url: &str, fallback: &str) -> String {
    let name = file_name(Path::new(&unquote(&UrlParts::split(url).path)));
    if name.is_empty() { fallback.to_string() } else { name }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn post_quantum_key_exchange_is_preferred() {
        let groups = rustls::crypto::aws_lc_rs::default_provider().kx_groups;
        assert_eq!(groups[0].name(), rustls::NamedGroup::X25519MLKEM768);
    }
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    /// An `Http` that gives queued answers and records the requests: (method, url, headers, body).
    pub type Sent = (String, String, Vec<(String, String)>, Option<Value>);
    pub type Answers = Rc<RefCell<VecDeque<Result<(u16, Vec<u8>)>>>>;

    #[derive(Clone, Default)]
    pub struct FakeHttp {
        pub answers: Answers,
        pub sent: Rc<RefCell<Vec<Sent>>>,
    }

    impl FakeHttp {
        pub fn new(answers: Vec<Result<(u16, Value)>>) -> Self {
            let fake = FakeHttp::default();
            for answer in answers {
                fake.answers.borrow_mut().push_back(answer.map(|(s, v)| (s, v.to_string().into_bytes())));
            }
            fake
        }

        pub fn urls(&self) -> Vec<String> {
            self.sent.borrow().iter().map(|s| s.1.clone()).collect()
        }
    }

    impl Http for FakeHttp {
        fn send(&self, request: Request) -> Result<Response> {
            let body = match &request.body {
                Body::Bytes(b) => serde_json::from_slice(b).ok(),
                _ => None,
            };
            self.sent.borrow_mut().push((request.method, request.url, request.headers, body));
            let (status, bytes) = self.answers.borrow_mut().pop_front().unwrap_or(Ok((200, b"{}".to_vec())))?;
            Ok(Response { status, body: Box::new(std::io::Cursor::new(bytes)) })
        }
    }

    fn client(answers: Vec<Result<(u16, Value)>>) -> (NexusClient, FakeHttp) {
        let http = FakeHttp::new(answers);
        let mut client = NexusClient::with_http("key", Box::new(http.clone()));
        client.sleep = |_| {};
        (client, http)
    }

    #[test]
    fn collection_refs() {
        let parse = |t: &str| parse_collection_ref(t, "morrowind").unwrap();
        let r = |slug: &str, rev| CollectionRef { game: "morrowind".into(), slug: slug.into(), revision: rev };
        assert_eq!(parse("https://www.nexusmods.com/games/morrowind/collections/8euesh"), r("8euesh", None));
        assert_eq!(parse("nxm://morrowind/collections/8euesh/revisions/1"), r("8euesh", Some(1)));
        assert_eq!(parse("https://next.nexusmods.com/morrowind/collections/8euesh?tab=mods"), r("8euesh", None));
        assert_eq!(parse("https://www.nexusmods.com/morrowind/collections/8euesh?revision=4"), r("8euesh", Some(4)));
        assert_eq!(parse("8euesh@3"), r("8euesh", Some(3)));
        assert!(parse_collection_ref("not a slug", "morrowind").is_err());
    }

    #[test]
    fn collection_info() {
        let found = json!({"data": {"collectionRevision": {"revisionNumber": 1, "collection": {
            "id": 1234, "name": "Fetcher's Almanac", "slug": "qheyjt", "game": {"domainName": "morrowind"}}}}});
        let (c, http) = client(vec![Ok((200, found))]);
        let info = c
            .collection_info(&CollectionRef { game: "morrowind".into(), slug: "qheyjt".into(), revision: Some(1) })
            .unwrap();
        assert_eq!(
            info,
            CollectionInfo {
                id: "1234".into(),
                name: Some("Fetcher's Almanac".into()),
                slug: "qheyjt".into(),
                game: "morrowind".into(),
                revision: Some(1)
            }
        );
        assert_eq!(http.sent.borrow()[0].3.as_ref().unwrap()["variables"]["revision"], 1);
        for answer in
            [json!({"data": {"collectionRevision": null}}), json!({"errors": [{"message": "Not found"}], "data": null})]
        {
            let (c, _) = client(vec![Ok((200, answer))]);
            let err = c
                .collection_info(&CollectionRef { game: "morrowind".into(), slug: "qheyjt".into(), revision: None })
                .unwrap_err();
            assert!(err.to_string().contains("Cannot find collection qheyjt"), "{err}");
        }
    }

    #[test]
    fn v3_download_link() {
        let (c, http) =
            client(vec![Ok((200, json!({"data": {"links": [{"url": "https://cdn/a"}, {"url": "https://cdn/b"}]}})))]);
        assert_eq!(c.file_url("morrowind", 1, 2).unwrap(), "https://cdn/a");
        assert!(http.urls()[0].contains("/v3/games/morrowind/mod-file-versions/2/download-link"));
    }

    #[test]
    fn falls_back_to_v1_on_404() {
        let (c, http) = client(vec![Ok((404, json!("gone"))), Ok((200, json!([{"URI": "https://cdn/v1"}])))]);
        let (url, _) = crate::util::capture_logs(|| c.file_url("morrowind", 1, 2));
        assert_eq!(url.unwrap(), "https://cdn/v1");
        assert!(http.urls()[1].contains("/v1/games/morrowind/mods/1/files/2/download_link.json"));
    }

    #[test]
    fn permission_errors_are_not_retried_on_v1() {
        let (c, http) = client(vec![Ok((403, json!("forbidden")))]);
        assert_eq!(c.file_url("morrowind", 1, 2).unwrap_err().status(), Some(403));
        assert_eq!(http.sent.borrow().len(), 1);
    }

    #[test]
    fn mod_files_parses_v1_and_tolerates_errors() {
        let (c, http) = client(vec![Ok((200, json!({"files": [{"file_id": 1, "name": "A"}, "junk"]})))]);
        let file = ModFile { file_id: Some(1), name: Some("A".into()), ..ModFile::default() };
        assert_eq!(c.mod_files("morrowind", 5), vec![file]);
        assert!(http.urls()[0].contains("/v1/games/morrowind/mods/5/files.json"));
        assert!(client(vec![Ok((404, json!("nope")))]).0.mod_files("morrowind", 5).is_empty());
        assert!(client(vec![Ok((200, json!(["not", "a", "dict"])))]).0.mod_files("morrowind", 5).is_empty());
    }

    #[test]
    fn the_key_goes_to_the_api_host_only() {
        let (c, http) = client(vec![]);
        for url in ["https://cdn.example/x", "https://api.nexusmods.com.evil.example/x", "https://evil.example/x"] {
            assert!(c.api(url, None, None).is_err(), "{url}");
        }
        assert!(http.sent.borrow().is_empty());
    }

    #[test]
    fn status_codes_are_reported() {
        for code in [401, 403] {
            let (c, _) = client(vec![Ok((code, json!("detail")))]);
            assert_eq!(
                c.api(&format!("{API_ROOT}/v1/users/validate.json"), None, None).unwrap_err().status(),
                Some(code)
            );
        }
        let (c, _) = client(vec![Ok((500, json!("server broke")))]);
        let err = c.api(&format!("{API_ROOT}/v1/x"), None, None).unwrap_err();
        assert_eq!(err.status(), Some(500));
        assert!(err.to_string().contains("server broke"));
    }

    #[test]
    fn rate_limit_is_retried_and_then_reported() {
        let (mut c, http) = client(vec![Ok((429, json!(""))), Ok((429, json!(""))), Ok((429, json!("")))]);
        thread_local!(static SLEEPS: RefCell<usize> = const { RefCell::new(0) });
        c.sleep = |_| SLEEPS.with(|s| *s.borrow_mut() += 1);
        assert_eq!(c.api(&format!("{API_ROOT}/v1/x"), None, None).unwrap_err().status(), Some(429));
        assert_eq!(SLEEPS.with(|s| *s.borrow()), 2);
        assert_eq!(http.sent.borrow().len(), 3);
    }

    #[test]
    fn redirects() {
        let key = vec![("apikey".to_string(), "KEY".to_string())];
        assert!(redirect("https://api.nexusmods.com/v1/x", "http://api.nexusmods.com/v1/x", &key).is_err());
        let (url, headers) = redirect("https://api.nexusmods.com/v1/x", "https://cdn.example/x", &key).unwrap();
        assert_eq!((url.as_str(), headers.len()), ("https://cdn.example/x", 0));
        let (url, headers) = redirect("https://api.nexusmods.com/v1/x", "/v1/y", &key).unwrap();
        assert_eq!((url.as_str(), headers), ("https://api.nexusmods.com/v1/y", key));
    }

    #[test]
    fn presigned_upload_needs_https_and_sends_no_api_key() {
        let dir = crate::testutil::tmp();
        let path = crate::testutil::touch(&dir.path().join("f.7z"), b"data");
        let http = FakeHttp::default();
        assert!(put_presigned(&http, "http://storage.example/x", &path, "f.7z", &"0".repeat(32)).is_err());
        put_presigned(&http, "https://storage.example/x", &path, "f.7z", &"0".repeat(32)).unwrap();
        let sent = http.sent.borrow();
        assert!(sent[0].2.iter().all(|(name, _)| name != "apikey"));
        assert!(sent[0].2.contains(&("content-md5".to_string(), "AAAAAAAAAAAAAAAAAAAAAA==".to_string())));
    }

    #[test]
    fn upload_sequence() {
        let (c, http) = client(vec![
            Ok((200, json!({"data": {"id": "u1", "presigned_url": "https://s3.example/put", "state": "created"}}))),
            Ok((200, json!({}))), // the PUT to storage
            Ok((200, json!({"data": {"state": "created"}}))),
            Ok((200, json!({"data": {"state": "available"}}))),
        ]);
        let dir = crate::testutil::tmp();
        let path = crate::testutil::touch(&dir.path().join("collection.7z"), b"hello");
        assert_eq!(c.upload_file(&path, "collection.7z").unwrap(), "u1");
        let sent = http.sent.borrow();
        let body = sent[0].3.as_ref().unwrap();
        assert_eq!(body["md5"], "5d41402abc4b2a76b9719d911017c592");
        assert_eq!(body["size_bytes"], 5);
        let paths: Vec<String> = sent.iter().map(|s| s.1.rsplit("/v3").next().unwrap().to_string()).collect();
        assert_eq!(paths, ["/uploads", "https://s3.example/put", "/uploads/u1/finalise", "/uploads/u1"]);
        assert_eq!(sent[1].0, "PUT");
    }

    #[test]
    fn download_urls() {
        let url = "https://cdn.example/cdn/100/43931/Unofficial Morrowind-43931-3-3-0.7z?expires=1&md5=a_b-c&user_id=2";
        assert_eq!(
            encode_url(url),
            "https://cdn.example/cdn/100/43931/Unofficial%20Morrowind-43931-3-3-0.7z?expires=1&md5=a_b-c&user_id=2"
        );
        let encoded = "https://cdn.example/a%20b/c.7z?x=1%2B2";
        assert_eq!(encode_url(encoded), encoded);
        assert_eq!(filename_from_url("https://x/a/b%20c.7z?y=1", "f"), "b c.7z");
        assert_eq!(filename_from_url("https://x/", "f"), "f");
    }

    #[test]
    fn download_errors() {
        let dir = crate::testutil::tmp();
        let http = FakeHttp::new(vec![Err(Error::new("boom"))]);
        let err = download(&http, "https://cdn.example/x.7z", &dir.path().join("x.7z"), None).unwrap_err();
        assert!(err.to_string().contains("Download of x.7z failed: boom"));
        assert!(download(&http, "http://cdn.example/x.7z", &dir.path().join("x.7z"), None).is_err());
        let http = FakeHttp::new(vec![Ok((200, json!("data")))]);
        let (result, _) = crate::util::capture_logs(|| {
            download(&http, "https://cdn.example/x.7z", &dir.path().join("x.7z"), Some("00"))
        });
        assert!(result.unwrap_err().to_string().contains("MD5 mismatch"));
        assert!(!dir.path().join("x.7z.part").exists());
    }
}
