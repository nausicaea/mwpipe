//! HTTP for the Nexus client: requests, redirects, uploads to presigned URLs and downloads.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::Duration;

use base64::Engine;
use md5::{Digest, Md5};

use crate::archives::gib;
use crate::bail;
use crate::util::{Context, Error, Result, UrlParts, file_name, hex, quote, redact, unquote};

use super::{API_HOST, user_agent};

const MAX_REDIRECTS: usize = 10;
/// A download stops when it gets no data for this time.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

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
    pub body: Box<dyn Read + Send>,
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
        bail!("The code does not follow a redirect that is not HTTPS: {}", redact(&target));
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
        let failed = |err: &dyn std::fmt::Display| Error::new(format!("{}: {err}", redact(&request.url)));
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
        bail!("Too many redirects: {}", redact(&request.url))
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
/// The download stops if the file is larger than `limit` bytes, or if no data comes for 120 seconds.
pub fn download(http: &dyn Http, url: &str, dest: &Path, md5: Option<&str>, limit: u64) -> Result<PathBuf> {
    download_with(http, url, dest, md5, limit, IDLE_TIMEOUT)
}

pub(crate) fn download_with(
    http: &dyn Http,
    url: &str,
    dest: &Path,
    md5: Option<&str>,
    limit: u64,
    idle: Duration,
) -> Result<PathBuf> {
    if UrlParts::split(url).scheme != "https" {
        bail!("The code does not use a download that is not HTTPS: {}", redact(url));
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
        let response = http.send(request).map_err(|e| e.to_string())?;
        if response.status >= 400 {
            return Err(format!("HTTP Error {}", response.status));
        }
        let mut out = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        let mut total = 0u64;
        for chunk in chunks(response.body, idle) {
            let chunk = chunk?;
            total += chunk.len() as u64;
            if total > limit {
                return Err(format!(
                    "the file is larger than the limit of {} GiB. If the file is correct, increase the limit \
                     with --extract-limit or MWPIPE_EXTRACT_LIMIT",
                    gib(limit)
                ));
            }
            digest.update(&chunk);
            out.write_all(&chunk).map_err(|e| e.to_string())?;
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

/// The data of `body` in chunks, or an error if no data comes for the time `idle`.
///
/// ureq has only a total timeout for a body, which would stop a large download on a slow connection. Thus a
/// thread reads the body, and the caller waits for each chunk with a timeout. After a timeout, the thread
/// stays blocked on the connection until the program stops.
fn chunks(
    mut body: Box<dyn Read + Send>,
    idle: Duration,
) -> impl Iterator<Item = std::result::Result<Vec<u8>, String>> {
    let (tx, rx) = sync_channel::<io::Result<Vec<u8>>>(4);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let chunk = match body.read(&mut buf) {
                Ok(0) => return, // the end: the receiver sees that the channel is closed
                Ok(n) => Ok(buf[..n].to_vec()),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => Err(err),
            };
            let failed = chunk.is_err();
            if tx.send(chunk).is_err() || failed {
                return;
            }
        }
    });
    std::iter::from_fn(move || match rx.recv_timeout(idle) {
        Ok(chunk) => Some(chunk.map_err(|e| e.to_string())),
        Err(RecvTimeoutError::Disconnected) => None,
        Err(RecvTimeoutError::Timeout) => Some(Err(format!("no data for {} seconds", idle.as_secs()))),
    })
}

/// GET a JSON document from a server that is not the Nexus API. The code does not send the API key.
/// Only HTTPS is accepted. An answer larger than `limit` bytes is an error. An HTTP error has its status
/// (`Error::status`).
pub fn get_json<T: serde::de::DeserializeOwned>(http: &dyn Http, url: &str, limit: u64) -> Result<T> {
    if UrlParts::split(url).scheme != "https" {
        bail!("Only HTTPS is accepted: {}", redact(url));
    }
    let headers =
        vec![("accept".to_string(), "application/json".to_string()), ("user-agent".to_string(), user_agent())];
    let request = Request {
        method: "GET".into(),
        url: url.to_string(),
        headers,
        body: Body::Empty,
        timeout: Duration::from_secs(60),
    };
    let response = http.send(request)?;
    if response.status >= 300 {
        return Err(Error::api(format!("HTTP {} for {}", response.status, redact(url)), response.status));
    }
    let mut raw = Vec::new();
    response.body.take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        bail!("The answer of {} is larger than {limit} bytes.", redact(url));
    }
    serde_json::from_slice(&raw).map_err(|err| Error::new(format!("{}: unexpected answer: {err}", redact(url))))
}

pub fn filename_from_url(url: &str, fallback: &str) -> String {
    let name = file_name(Path::new(&unquote(&UrlParts::split(url).path)));
    if name.is_empty() { fallback.to_string() } else { name }
}
