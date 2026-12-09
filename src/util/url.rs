//! URLs, as Python's `urllib.parse` splits and encodes them.

use std::fmt::Write as _;

/// The parts of a URL, as Python's `urllib.parse.urlsplit` gives them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UrlParts {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub query: String,
    pub fragment: String,
}

impl UrlParts {
    pub fn split(url: &str) -> UrlParts {
        let mut parts = UrlParts::default();
        let mut rest = url;
        if let Some(colon) = url.find(':') {
            let scheme = &url[..colon];
            if colon > 0
                && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
            {
                parts.scheme = scheme.to_lowercase();
                rest = &url[colon + 1..];
            }
        }
        if let Some(after) = rest.strip_prefix("//") {
            let end = after.find(['/', '?', '#']).unwrap_or(after.len());
            parts.netloc = after[..end].to_string();
            rest = &after[end..];
        }
        if let Some((before, fragment)) = rest.split_once('#') {
            parts.fragment = fragment.to_string();
            rest = before;
        }
        if let Some((before, query)) = rest.split_once('?') {
            parts.query = query.to_string();
            rest = before;
        }
        parts.path = rest.to_string();
        parts
    }

    /// The host name in lower case, without user information and port. "" if there is none.
    pub fn hostname(&self) -> String {
        let host = self.netloc.rsplit_once('@').map_or(self.netloc.as_str(), |(_, h)| h);
        let host = if let Some(inner) = host.strip_prefix('[') {
            inner.split(']').next().unwrap_or("")
        } else {
            host.split(':').next().unwrap_or("")
        };
        host.to_lowercase()
    }

    pub fn join(&self) -> String {
        let mut url = String::new();
        if !self.scheme.is_empty() {
            url.push_str(&self.scheme);
            url.push(':');
        }
        if !self.netloc.is_empty() || self.scheme == "https" || self.scheme == "http" {
            url.push_str("//");
            url.push_str(&self.netloc);
        }
        url.push_str(&self.path);
        if !self.query.is_empty() {
            url.push('?');
            url.push_str(&self.query);
        }
        if !self.fragment.is_empty() {
            url.push('#');
            url.push_str(&self.fragment);
        }
        url
    }

    /// The first value of a query parameter (with '+' as a space and %-escapes decoded).
    pub fn query_param(&self, name: &str) -> Option<String> {
        self.query.split(['&', ';']).find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (unquote(&key.replace('+', " ")) == name).then(|| unquote(&value.replace('+', " ")))
        })
    }
}

/// The URL without user information, query and fragment, for messages and logs. The query of a download
/// link or of a presigned upload URL contains a token.
pub fn redact(url: &str) -> String {
    let mut parts = UrlParts::split(url);
    if let Some((_, host)) = parts.netloc.rsplit_once('@') {
        parts.netloc = host.to_string();
    }
    parts.query.clear();
    parts.fragment.clear();
    parts.join()
}

/// Percent-encode `text` as Python's `urllib.parse.quote(text, safe)` does.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) || safe.as_bytes().contains(&byte) {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Decode %-escapes (invalid UTF-8 becomes U+FFFD).
pub fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let digit = |b: u8| (b as char).to_digit(16);
            if let (Some(high), Some(low)) = (digit(bytes[i + 1]), digit(bytes[i + 2])) {
                out.push(u8::try_from(high * 16 + low).expect("two hex digits"));
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_parts() {
        let parts = UrlParts::split("nxm://Morrowind/mods/3/files/33?key=abc&file_id=4#x");
        assert_eq!((parts.scheme.as_str(), parts.hostname().as_str()), ("nxm", "morrowind"));
        assert_eq!((parts.path.as_str(), parts.fragment.as_str()), ("/mods/3/files/33", "x"));
        assert_eq!(parts.query_param("file_id").as_deref(), Some("4"));
        assert_eq!(UrlParts::split("https://user@Host.example:8443/p").hostname(), "host.example");
        assert_eq!(unquote("a%20b%2"), "a b%2");
    }

    #[rstest::rstest]
    #[case::query("https://cdn.example/a.7z?md5=x&expires=1#f", "https://cdn.example/a.7z")]
    #[case::user("https://user:pw@cdn.example/a.7z", "https://cdn.example/a.7z")]
    #[case::plain("https://api.nexusmods.com/v1/x.json", "https://api.nexusmods.com/v1/x.json")]
    fn redacted_urls(#[case] url: &str, #[case] expected: &str) {
        assert_eq!(redact(url), expected);
    }
}
