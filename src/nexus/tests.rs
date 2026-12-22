use super::http::{Response, download_with, encode_url, redirect};
use super::*;
use rstest::rstest;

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
        let body = crate::testutil::json_body(&request.body);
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

#[rstest]
#[case::url("https://www.nexusmods.com/games/morrowind/collections/8euesh", None)]
#[case::nxm_link("nxm://morrowind/collections/8euesh/revisions/1", Some(1))]
#[case::next_site("https://next.nexusmods.com/morrowind/collections/8euesh?tab=mods", None)]
#[case::revision_query("https://www.nexusmods.com/morrowind/collections/8euesh?revision=4", Some(4))]
#[case::slug_and_revision("8euesh@3", Some(3))]
fn collection_refs(#[case] text: &str, #[case] revision: Option<u64>) {
    let expected = CollectionRef { game: "morrowind".into(), slug: "8euesh".into(), revision };
    assert_eq!(parse_collection_ref(text, "morrowind").unwrap(), expected);
}

#[test]
fn bad_collection_ref() {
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
}

#[rstest]
#[case::no_revision(json!({"data": {"collectionRevision": null}}), "no such collection")]
#[case::error(json!({"errors": [{"message": "Not found"}], "data": null}), "Not found")]
fn an_unknown_collection_is_an_error(#[case] answer: Value, #[case] detail: &str) {
    let (c, _) = client(vec![Ok((200, answer))]);
    let reference = CollectionRef { game: "morrowind".into(), slug: "qheyjt".into(), revision: None };
    let err = c.collection_info(&reference).unwrap_err();
    assert_eq!(err.to_string(), format!("Cannot find collection qheyjt on Nexus: {detail}"));
}

#[test]
fn v3_download_link() {
    let (c, http) =
        client(vec![Ok((200, json!({"data": {"links": [{"url": "https://cdn/a"}, {"url": "https://cdn/b"}]}})))]);
    assert_eq!(c.file_url("morrowind", ModId(1), FileId(2)).unwrap(), "https://cdn/a");
    assert!(http.urls()[0].contains("/v3/games/morrowind/mod-file-versions/2/download-link"));
}

#[rstest]
#[case::not_found(404, json!("gone"))]
#[case::gone(410, json!("gone"))]
#[case::server_error(500, json!("down"))]
#[case::no_links(200, json!({"data": {"links": []}}))]
#[case::other_types(200, json!({"data": {"links": "x"}}))]
fn falls_back_to_v1(#[case] status: u16, #[case] answer: Value) {
    let (c, http) = client(vec![Ok((status, answer)), Ok((200, json!([{"URI": "https://cdn/v1"}])))]);
    let (url, _) = crate::util::capture_logs(|| c.file_url("morrowind", ModId(1), FileId(2)));
    assert_eq!(url.unwrap(), "https://cdn/v1");
    assert!(http.urls()[1].contains("/v1/games/morrowind/mods/1/files/2/download_link.json"));
}

#[rstest]
#[case::empty_list(json!([]))]
#[case::other_type(json!({"URI": "https://cdn/v1"}))]
fn no_link_from_v3_and_v1_is_an_error(#[case] answer: Value) {
    let (c, _) = client(vec![Ok((404, json!("gone"))), Ok((200, answer))]);
    let (url, _) = crate::util::capture_logs(|| c.file_url("morrowind", ModId(1), FileId(2)));
    assert!(url.unwrap_err().to_string().contains("no download mirrors for mod 1 file 2"));
}

#[test]
fn permission_errors_are_not_retried_on_v1() {
    let (c, http) = client(vec![Ok((403, json!("forbidden")))]);
    assert_eq!(c.file_url("morrowind", ModId(1), FileId(2)).unwrap_err().status(), Some(403));
    assert_eq!(http.sent.borrow().len(), 1);
}

#[test]
fn mod_files_parses_v1_and_tolerates_errors() {
    let (c, http) = client(vec![Ok((200, json!({"files": [{"file_id": 1, "name": "A"}, "junk"]})))]);
    let file = ModFile { file_id: Some(FileId(1)), name: Some("A".into()), ..ModFile::default() };
    assert_eq!(c.mod_files("morrowind", ModId(5)), vec![file]);
    assert!(http.urls()[0].contains("/v1/games/morrowind/mods/5/files.json"));
    assert_eq!(client(vec![Ok((404, json!("nope")))]).0.mod_files("morrowind", ModId(5)), []);
    assert_eq!(client(vec![Ok((200, json!(["not", "a", "dict"])))]).0.mod_files("morrowind", ModId(5)), []);
}

#[rstest]
fn the_key_goes_to_the_api_host_only(
    #[values("https://cdn.example/x", "https://api.nexusmods.com.evil.example/x", "https://evil.example/x")] url: &str,
) {
    let (c, http) = client(vec![]);
    assert!(c.api(url, None, None).is_err());
    assert!(http.sent.borrow().is_empty());
}

#[test]
fn server_error_is_reported() {
    let (c, _) = client(vec![Ok((500, json!("server broke")))]);
    let err = c.api(&format!("{API_ROOT}/v1/x"), None, None).unwrap_err();
    assert_eq!(err.status(), Some(500));
    assert!(err.to_string().contains("server broke"));
}

#[rstest]
#[case::success_after_one_retry(vec![429, 200], Some(200), &[30])]
#[case::success_after_two_retries(vec![429, 429, 200], Some(200), &[30, 60])]
#[case::limit_after_three_attempts(vec![429, 429, 429], Some(429), &[30, 60])]
#[case::no_retry_for_other_errors(vec![500, 200], Some(500), &[])]
fn rate_limit_is_retried(#[case] statuses: Vec<u16>, #[case] result: Option<u16>, #[case] waits: &[u64]) {
    thread_local!(static WAITS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) });
    WAITS.with(|w| w.borrow_mut().clear());
    let sends = statuses.iter().position(|s| *s != 429).map_or(statuses.len(), |i| i + 1);
    let (mut c, http) = client(statuses.into_iter().map(|s| Ok((s, json!({"ok": s})))).collect());
    c.sleep = |d| WAITS.with(|w| w.borrow_mut().push(d.as_secs()));
    let answer = c.api(&format!("{API_ROOT}/v1/x"), None, None);
    assert_eq!(
        answer.as_ref().map_or_else(Error::status, |v| v["ok"].as_u64().and_then(|s| u16::try_from(s).ok())),
        result
    );
    assert_eq!(WAITS.with(|w| w.borrow().clone()), waits);
    assert_eq!(http.sent.borrow().len(), sends);
}

#[rstest]
#[case::success(200, None)]
#[case::last_success(299, None)]
#[case::redirect_is_an_error(300, Some("Nexus API error 300"))]
#[case::bad_key(401, Some("Nexus rejected the API key (401)."))]
#[case::forbidden(403, Some("Nexus refused the request (403): not Premium"))]
#[case::not_found(404, Some("Nexus API error 404"))]
fn api_status(#[case] status: u16, #[case] error: Option<&str>) {
    let (c, _) = client(vec![Ok((status, json!({"detail": "text"})))]);
    match (c.api(&format!("{API_ROOT}/v1/x"), None, None), error) {
        (Ok(value), None) => assert_eq!(value, json!({"detail": "text"})),
        (Err(err), Some(start)) => {
            assert_eq!(err.status(), Some(status));
            assert!(err.to_string().starts_with(start), "{err}");
        }
        (other, _) => panic!("unexpected answer {other:?}"),
    }
}

#[rstest]
#[case::api_to_http("https://api.nexusmods.com/v1/x", "http://api.nexusmods.com/v1/x", "apikey", None)]
#[case::api_to_cdn("https://api.nexusmods.com/v1/x", "https://cdn.example/x", "apikey", Some(("https://cdn.example/x", false)))]
#[case::api_to_api("https://api.nexusmods.com/v1/x", "/v1/y", "apikey", Some(("https://api.nexusmods.com/v1/y", true)))]
#[case::tts_to_other_host("https://tts.example/v1/x", "https://other.example/x", "authorization", Some(("https://other.example/x", false)))]
#[case::tts_to_same_host("https://tts.example/v1/x", "/v1/y", "authorization", Some(("https://tts.example/v1/y", true)))]
fn redirects(
    #[case] url: &str,
    #[case] location: &str,
    #[case] header: &str,
    #[case] expected: Option<(&str, bool)>, // the target, and true if it gets the key
) {
    let headers = vec![(header.to_string(), "KEY".to_string())];
    let result = redirect(url, location, &headers).ok();
    let expected = expected.map(|(url, key)| (url.to_string(), if key { headers } else { vec![] }));
    assert_eq!(result, expected);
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

#[rstest]
#[case::raw_space(
    "https://cdn.example/cdn/100/43931/Unofficial Morrowind-43931-3-3-0.7z?expires=1&md5=a_b-c&user_id=2",
    "https://cdn.example/cdn/100/43931/Unofficial%20Morrowind-43931-3-3-0.7z?expires=1&md5=a_b-c&user_id=2"
)]
#[case::encoded_already("https://cdn.example/a%20b/c.7z?x=1%2B2", "https://cdn.example/a%20b/c.7z?x=1%2B2")]
fn download_urls_are_encoded(#[case] url: &str, #[case] expected: &str) {
    assert_eq!(encode_url(url), expected);
}

#[rstest]
#[case::encoded_name("https://x/a/b%20c.7z?y=1", "b c.7z")]
#[case::no_name("https://x/", "fallback")]
fn file_names_of_urls(#[case] url: &str, #[case] expected: &str) {
    assert_eq!(filename_from_url(url, "fallback"), expected);
}

#[test]
fn download_errors() {
    let dir = crate::testutil::tmp();
    let http = FakeHttp::new(vec![Err(Error::new("boom"))]);
    let err = download(&http, "https://cdn.example/x.7z", &dir.path().join("x.7z"), None, DEFAULT_LIMIT).unwrap_err();
    assert!(err.to_string().contains("Download of x.7z failed: boom"));
    let err = download(&http, "http://cdn.example/x.7z?token=secret", &dir.path().join("x.7z"), None, DEFAULT_LIMIT)
        .unwrap_err();
    assert!(!err.to_string().contains("secret"), "{err}");
    let http = FakeHttp::new(vec![Ok((200, json!("data")))]);
    let (result, _) = crate::util::capture_logs(|| {
        download(&http, "https://cdn.example/x.7z", &dir.path().join("x.7z"), Some("00"), DEFAULT_LIMIT)
    });
    assert!(result.unwrap_err().to_string().contains("MD5 mismatch"));
    assert!(!dir.path().join("x.7z.part").exists());
}

/// An `Http` whose body gives `data` and then blocks (it does not end).
struct StallingHttp(&'static [u8]);

impl Http for StallingHttp {
    fn send(&self, _: Request) -> Result<Response> {
        let stall = std::iter::repeat_with(|| -> std::io::Result<u8> {
            std::thread::sleep(Duration::from_secs(3600));
            Ok(0)
        });
        let body = std::io::Read::chain(std::io::Cursor::new(self.0), ByteReader(Box::new(stall)));
        Ok(Response { status: 200, body: Box::new(body) })
    }
}

struct ByteReader(Box<dyn Iterator<Item = std::io::Result<u8>> + Send>);

impl std::io::Read for ByteReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        buf[0] = self.0.next().unwrap_or(Ok(0))?;
        Ok(1)
    }
}

#[rstest]
#[case::idle(StallingHttp(b"abc"), 1 << 20, Duration::from_millis(50), "no data for")]
#[case::too_large(StallingHttp(b"0123456789"), 5, Duration::from_secs(60), "larger than the limit")]
fn download_stops(#[case] http: StallingHttp, #[case] limit: u64, #[case] idle: Duration, #[case] message: &str) {
    let dir = crate::testutil::tmp();
    let dest = dir.path().join("x.7z");
    let err = download_with(&http, "https://cdn.example/x.7z", &dest, None, limit, idle).unwrap_err();
    assert!(err.to_string().contains(message), "{err}");
    assert!(!dest.exists() && !dir.path().join("x.7z.part").exists());
}

#[test]
fn download_within_the_limit_passes() {
    let dir = crate::testutil::tmp();
    let http = FakeHttp::new(vec![Ok((200, json!("data")))]);
    let dest = download(&http, "https://cdn.example/x.7z", &dir.path().join("x.7z"), None, 6).unwrap();
    assert_eq!(fs::read_to_string(dest).unwrap(), "\"data\"");
}

#[test]
fn api_errors_do_not_show_the_query() {
    let (client, _) = client(vec![Ok((500, json!("down")))]);
    let err = client.api("https://api.nexusmods.com/v1/x.json?key=secret", None, None).unwrap_err();
    assert!(!err.to_string().contains("secret"), "{err}");
}

#[rstest]
#[case::at_the_limit(4, true)]
#[case::too_large(5, false)]
fn an_api_answer_has_a_size_limit(#[case] size: usize, #[case] expected: bool) {
    let response = Response { status: 200, body: Box::new(std::io::Cursor::new(vec![0; size])) };
    assert_eq!(response.read_up_to(4).is_ok(), expected);
}

fn collection_ref() -> CollectionRef {
    CollectionRef { game: "morrowind".into(), slug: "qheyjt".into(), revision: Some(2) }
}

/// The answer to a collection lookup with this download link.
fn revision_answer(link: &str) -> Value {
    json!({"data": {"collectionRevision": {"revisionNumber": 2, "downloadLink": link, "collection": {"name": "C"}}}})
}

#[rstest]
#[case::list("/v2/x", json!({"download_links": [{"URI": "https://cdn/a"}, {"URI": "https://cdn/b"}]}))]
#[case::one_link("v2/x", json!({"download_link": {"URI": "https://cdn/a"}}))]
#[case::full_url("https://api.nexusmods.com/v2/x", json!({"download_links": [{"URI": "https://cdn/a"}]}))]
fn collection_archive_link(#[case] link: &str, #[case] links: Value) {
    let (c, http) = client(vec![Ok((200, revision_answer(link))), Ok((200, links))]);
    let expected = CollectionArchive { url: "https://cdn/a".into(), revision: 2, collection_name: "C".into() };
    assert_eq!(c.collection_archive(&collection_ref()).unwrap(), expected);
    assert_eq!(http.urls(), ["https://api.nexusmods.com/v2/graphql", "https://api.nexusmods.com/v2/x"]);
}

#[rstest]
#[case::no_links(json!({}))]
#[case::empty_list(json!({"download_links": []}))]
#[case::empty_uri(json!({"download_links": [{"URI": ""}]}))]
#[case::other_types(json!({"download_links": "x", "download_link": 5}))]
fn collection_archive_without_a_link_is_an_error(#[case] links: Value) {
    let (c, _) = client(vec![Ok((200, revision_answer("/v2/x"))), Ok((200, links))]);
    let err = c.collection_archive(&collection_ref()).unwrap_err();
    assert!(err.to_string().contains("no download link"), "{err}");
}

#[test]
fn collection_archive_reports_the_lookup_error() {
    let (c, http) = client(vec![Ok((200, json!({"errors": [{"message": "Not found"}], "data": null})))]);
    let err = c.collection_archive(&collection_ref()).unwrap_err();
    assert_eq!(err.to_string(), "The collection lookup failed: Not found");
    assert_eq!(http.sent.borrow().len(), 1);
}

/// The link comes from an answer of the API. The key must not go to a different host.
#[test]
fn collection_archive_sends_no_key_to_a_different_host() {
    let (c, http) = client(vec![Ok((200, revision_answer("https://evil.example/x?token=secret")))]);
    let err = c.collection_archive(&collection_ref()).unwrap_err().to_string();
    assert!(err.contains("does not send the API key") && !err.contains("secret"), "{err}");
    assert_eq!(http.urls(), ["https://api.nexusmods.com/v2/graphql"]);
}

#[rstest]
#[case::in_data("12", json!({"data": {"name": "C"}}), Some("C"), 1)]
#[case::at_the_top("12", json!({"name": "C"}), Some("C"), 1)]
#[case::no_name("12", json!({"data": {}}), None, 1)]
#[case::not_a_number("../users", json!({"name": "C"}), None, 0)]
#[case::empty("", json!({"name": "C"}), None, 0)]
fn collection_name(#[case] id: &str, #[case] answer: Value, #[case] name: Option<&str>, #[case] requests: usize) {
    let (c, http) = client(vec![Ok((200, answer))]);
    assert_eq!(c.collection_name("morrowind", id).as_deref(), name);
    assert_eq!(http.sent.borrow().len(), requests);
}

#[rstest]
#[case::premium(json!({"name": "A", "is_premium": true}), None)]
#[case::not_premium(json!({"name": "A", "is_premium": false}), Some("account A is not Premium"))]
#[case::no_fields(json!({}), Some("account (no name) is not Premium"))]
fn premium_is_necessary(#[case] user: Value, #[case] error: Option<&str>) {
    let (c, http) = client(vec![Ok((200, user))]);
    for _ in 0..2 {
        match (c.require_premium(), error) {
            (Ok(()), None) => {}
            (Err(err), Some(text)) => assert!(err.to_string().contains(text), "{err}"),
            (other, _) => panic!("unexpected result {other:?}"),
        }
    }
    assert_eq!(http.urls(), ["https://api.nexusmods.com/v1/users/validate.json"]); // the second call uses the first answer
}

#[test]
fn mod_and_file_lookup() {
    let page = json!({"data": {"name": "A", "version": 1.5, "adult_content": 1, "main_file_version": {"game_scoped_id": "20"}}});
    let (c, http) = client(vec![
        Ok((200, page)),
        Ok((200, json!({"data": {"version": "2", "size_in_bytes": "300"}}))),
        Ok((200, json!({"data": "x"}))),
    ]);
    let page = c.mod_info("morrowind", ModId(2)).unwrap();
    assert_eq!((page.name.as_deref(), page.version.as_deref(), page.adult_content), (Some("A"), Some("1.5"), true));
    assert_eq!(page.main_file_version.unwrap().game_scoped_id, Some(FileId(20)));
    let file = c.file_version("morrowind", FileId(20)).unwrap();
    assert_eq!((file.version.as_deref(), file.size_in_bytes), (Some("2"), Some(300)));
    assert!(c.mod_info("morrowind", ModId(3)).unwrap().name.is_none()); // an answer of another type
    let paths = ["mods/2", "mod-file-versions/20", "mods/3"];
    assert_eq!(http.urls(), paths.map(|p| format!("https://api.nexusmods.com/v3/games/morrowind/{p}")));
}

#[rstest]
#[case::new_collection(None, "collections")]
#[case::new_revision(Some("77"), "collections/77/revisions")]
fn create_collection(#[case] id: Option<&str>, #[case] path: &str) {
    let (c, http) = client(vec![Ok((201, json!({"data": {"id": 77, "slug": "abc", "revision_number": 1}})))]);
    let collection_manifest = V3Manifest { info: std::collections::BTreeMap::new(), mods: vec![] };
    let data = CollectionData { adult_content: true, collection_manifest, collection_schema_id: 1 };
    let created = c.create_collection("u1", &data, id).unwrap();
    assert_eq!((created.id, created.slug.as_deref()), (Some(77.into()), Some("abc")));
    let sent = http.sent.borrow();
    assert_eq!(
        (sent[0].0.as_str(), sent[0].1.as_str()),
        ("POST", format!("https://api.nexusmods.com/v3/{path}").as_str())
    );
    let body = sent[0].3.as_ref().unwrap();
    assert_eq!((&body["upload_id"], &body["collection_data"]["adult_content"]), (&json!("u1"), &json!(true)));
}

#[rstest]
#[case::no_id(vec![json!({"data": {}})], "no ID for the upload")]
#[case::http_link(vec![json!({"data": {"id": "u1", "presigned_url": "http://s3.example/put"}})], "not HTTPS")]
#[case::never_available(vec![json!({"data": {"id": "u1", "presigned_url": "https://s3.example/put"}})], "still \"unknown\"")]
fn upload_that_fails(#[case] answers: Vec<Value>, #[case] message: &str) {
    let dir = crate::testutil::tmp();
    let path = crate::testutil::touch(&dir.path().join("c.7z"), b"x");
    let (c, http) = client(answers.into_iter().map(|a| Ok((200, a))).collect());
    let err = c.upload_file(&path, "c.7z").unwrap_err().to_string();
    assert!(err.contains(message), "{err}");
    assert!(http.sent.borrow().len() <= 33); // the session, the PUT, the finalise request and 30 checks
}

#[test]
fn upload_of_a_very_large_file_is_refused() {
    let dir = crate::testutil::tmp();
    let path = dir.path().join("c.7z");
    fs::File::create(&path).unwrap().set_len(MULTIPART_LIMIT).unwrap(); // a sparse file: it uses no disk space
    let (c, http) = client(vec![]);
    assert!(c.upload_file(&path, "c.7z").unwrap_err().to_string().contains("100 MiB"));
    assert!(http.sent.borrow().is_empty());
}

#[test]
fn upload_error_of_the_storage_is_reported() {
    let dir = crate::testutil::tmp();
    let path = crate::testutil::touch(&dir.path().join("f.7z"), b"data");
    let http = FakeHttp::new(vec![Ok((403, json!("expired")))]);
    let err =
        put_presigned(&http, "https://storage.example/x?sig=secret", &path, "f.7z", "00").unwrap_err().to_string();
    assert!(err.contains("(403)") && err.contains("expired") && !err.contains("secret"), "{err}");
}

#[rstest]
#[case::empty(b"", Some(json!({})))]
#[case::spaces(b" \n", Some(json!({})))]
#[case::html(b"<html>", None)]
#[case::cut_json(b"{\"a\": ", None)]
fn api_answer_that_is_not_json(#[case] body: &[u8], #[case] expected: Option<Value>) {
    let (c, http) = client(vec![]);
    http.answers.borrow_mut().push_back(Ok((200, body.to_vec())));
    match (c.api(&format!("{API_ROOT}/v1/x?key=secret"), None, None), expected) {
        (Ok(value), Some(expected)) => assert_eq!(value, expected),
        (Err(err), None) => {
            let err = err.to_string();
            assert!(err.contains("invalid JSON") && !err.contains("secret"), "{err}");
        }
        (other, _) => panic!("unexpected answer {other:?}"),
    }
}

#[rstest]
#[case::same_folder("y", Some("https://api.nexusmods.com/v1/y"))]
#[case::other_host_without_a_scheme("//cdn.example/x", Some("https://cdn.example/x"))]
#[case::other_scheme("file:///etc/passwd", None)]
fn redirect_targets(#[case] location: &str, #[case] expected: Option<&str>) {
    let key = vec![("apikey".to_string(), "KEY".to_string())];
    let result = redirect("https://api.nexusmods.com/v1/x", location, &key).ok();
    assert_eq!(result.as_ref().map(|(url, _)| url.as_str()), expected);
    if let Some((url, headers)) = result {
        assert_eq!(headers.is_empty(), !url.starts_with("https://api.nexusmods.com/"));
    }
}

/// An `Http` whose body gives some data and then an error.
struct BrokenHttp;

impl Http for BrokenHttp {
    fn send(&self, _: Request) -> Result<Response> {
        let error = std::iter::once_with(|| Err(std::io::Error::other("connection reset")));
        let body = std::io::Read::chain(std::io::Cursor::new(b"abc"), ByteReader(Box::new(error)));
        Ok(Response { status: 200, body: Box::new(body) })
    }
}

#[rstest]
#[case::http_status(Box::new(FakeHttp::new(vec![Ok((404, json!("gone")))])), "HTTP Error 404")]
#[case::connection(Box::new(BrokenHttp), "connection reset")]
fn a_failed_download_leaves_no_file(#[case] http: Box<dyn Http>, #[case] message: &str) {
    let dir = crate::testutil::tmp();
    let dest = dir.path().join("x.7z");
    let err = download(http.as_ref(), "https://cdn.example/x.7z", &dest, None, DEFAULT_LIMIT).unwrap_err();
    assert!(err.to_string().contains(message), "{err}");
    assert_eq!(crate::testutil::names_in(dir.path()), [] as [&str; 0]);
}
