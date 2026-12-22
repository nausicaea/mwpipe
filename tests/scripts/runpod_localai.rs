//! Tests for `scripts/runpod-localai.py`, with a fake HTTP server for RunPod and LocalAI.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Output;

use rstest::rstest;

use super::{PASSWORD, python, stderr};

/// A fake HTTP server for RunPod and LocalAI. It answers "METHOD /path" from a table (a route with several
/// answers gives them in order, and then the last one again), sets the cookie `session=admin` or `session=user`
/// on a sign-in, and logs each request as "METHOD /path [cookie] [authorization] body".
struct FakeHttp {
    url: String,
    requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeHttp {
    fn start(answers: Vec<(String, u16, String)>) -> FakeHttp {
        use std::collections::{HashMap, VecDeque};
        use std::io::{BufRead, BufReader, Read, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut table: HashMap<String, VecDeque<(u16, String)>> = HashMap::new();
        for (route, code, body) in answers {
            table.entry(route).or_default().push_back((code, body));
        }
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
                let (mut length, mut cookie, mut auth, mut agent) = (0, String::new(), String::new(), String::new());
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap_or((header, ""));
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap_or(0),
                        "cookie" => cookie = format!("[{}] ", value.trim()),
                        "authorization" => auth = format!("[{}] ", value.trim()),
                        "user-agent" => agent = value.trim().to_string(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let route = format!("{method} {path}");
                log.lock().unwrap().push(format!("{route} {cookie}{auth}{}", String::from_utf8_lossy(&body)));
                let (code, answer) = match table.get_mut(&route) {
                    // as the proxy of RunPod (Cloudflare, error 1010)
                    _ if agent.starts_with("Python-urllib") => (403, CLOUDFLARE_1010.to_string()),
                    Some(list) if list.len() > 1 => list.pop_front().unwrap(),
                    Some(list) => list[0].clone(),
                    None => (404, r#"{"error":"not found"}"#.to_string()),
                };
                let session = match path.rsplit_once("/api/auth/") {
                    Some((_, "login")) if code == 200 => "Set-Cookie: session=admin; Path=/; Secure; HttpOnly\r\n",
                    Some((_, "register")) if code == 201 => "Set-Cookie: session=user; Path=/; Secure; HttpOnly\r\n",
                    _ => "",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n{session}\r\n{answer}",
                    answer.len()
                );
            }
        });
        FakeHttp { url, requests }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// The answer of the proxy of RunPod to the default User-Agent of urllib.
const CLOUDFLARE_1010: &str = r#"{"title":"Error 1010: Access denied","status":403,"detail":"The site owner has blocked access based on your browser's signature."}"#;

/// The answers of the fake RunPod API (/runpod) and LocalAI on the pod abc123 (/abc123).
const POD_ANSWERS: &[(&str, u16, &str)] = &[
    ("POST /runpod/v2/pods", 201, r#"{"id":"abc123","dataCenterId":"EU-RO-1"}"#),
    ("GET /runpod/v2/queued-pods/q1", 200, r#"{"id":"q1","status":"DEPLOYED","podId":"abc123"}"#),
    ("GET /runpod/v2/network-volumes/nv1", 200, r#"{"id":"nv1","dataCenter":"EUR-IS-1"}"#),
    ("GET /abc123/api/auth/status", 200, r#"{"authEnabled":true,"hasUsers":true}"#),
    ("POST /abc123/api/auth/login", 200, r#"{"user":{"role":"admin"}}"#),
    (
        "GET /abc123/api/auth/admin/users",
        200,
        r#"{"users":[{"id":"u1","email":"mwpipe@mwpipe.invalid"},{"id":"a1","email":"owner@example.test"}]}"#,
    ),
    ("DELETE /abc123/api/auth/admin/users/u1", 200, r#"{"message":"user deleted"}"#),
    ("POST /abc123/api/auth/admin/invites", 201, r#"{"code":"INVITE"}"#),
    ("POST /abc123/api/auth/register", 201, r#"{"user":{"role":"user"}}"#),
    ("POST /abc123/api/auth/api-keys", 201, r#"{"key":"lai-NEWKEY"}"#),
    ("GET /abc123/v1/models", 200, r#"{"data":[{"id":"omnivoice-cpp-hq"}]}"#),
];

const OLD_CONFIG: &str = "[tts]\nendpoint = \"https://old111-8080.proxy.runpod.net/v1\"\nname = \"runpod\"\n";
const BUSY: &str = r#"{"detail":"There are no longer any instances available","status":400}"#;

/// Run scripts/runpod-localai.py against the fake server. `first` comes before the answers of POD_ANSWERS for the
/// same route; `instead` replaces them (status 0: no answer). Return the output, the requests and the directory.
fn runpod_localai(
    args: &[&str],
    first: &[(&str, u16, &str)],
    instead: &[(&str, u16, &str)],
) -> (Output, Vec<String>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut answers: Vec<(String, u16, String)> =
        first.iter().map(|(r, c, b)| (r.to_string(), *c, b.to_string())).collect();
    for (route, code, body) in POD_ANSWERS {
        match instead.iter().find(|(r, _, _)| r == route) {
            Some((_, 0, _)) => {}
            Some((r, c, b)) => answers.push((r.to_string(), *c, b.to_string())),
            None => answers.push((route.to_string(), *code, body.to_string())),
        }
    }
    let server = FakeHttp::start(answers);
    fs::write(dir.path().join("keys"), "other=x\nrunpod=OLDKEY\n").unwrap();
    fs::write(dir.path().join("voices.toml"), OLD_CONFIG).unwrap();
    let path = |name: &str| dir.path().join(name).display().to_string();
    let (keys, config) = (path("keys"), path("voices.toml"));
    let (api, localai) = (format!("{}/runpod", server.url), format!("{}/{{pod}}", server.url));
    let env = [
        ("RUNPOD_API_URL", api.as_str()),
        ("LOCALAI_URL", localai.as_str()),
        ("TTS_KEY_FILE", keys.as_str()),
        ("VOICES_CONFIG", config.as_str()),
        ("RUNPOD_API_KEY", "rp-SECRETKEY"),
        ("LOCALAI_ADMIN_EMAIL", "owner@example.test"),
        ("LOCALAI_ADMIN_PASSWORD", PASSWORD),
        ("RUNPOD_LOCALAI_INTERVAL", "0"),
        ("RUNPOD_LOCALAI_RETRY", "0"),
        ("RUNPOD_LOCALAI_TIMEOUT", "0"),
    ];
    let output = python("scripts/runpod-localai.py", args, &env);
    (output, server.requests(), dir)
}

/// The JSON body of the first request to `route`.
fn request_body(requests: &[String], route: &str) -> serde_json::Value {
    let line = requests.iter().find(|l| l.starts_with(&format!("{route} "))).unwrap_or_else(|| panic!("{requests:?}"));
    let body = &line[line.find('{').unwrap_or_else(|| panic!("{line}"))..];
    serde_json::from_str(body).unwrap()
}

#[test]
fn runpod_localai_makes_a_pod_and_a_new_key_for_mwpipe() {
    let (output, requests, dir) = runpod_localai(&["--template", "tpl1", "NVIDIA RTX A4000"], &[], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let pod = request_body(&requests, "POST /runpod/v2/pods");
    assert_eq!(pod["templateId"], "tpl1");
    assert_eq!(pod["gpu"], serde_json::json!({"id": "NVIDIA RTX A4000", "count": 1}));
    assert_eq!(pod["cloud"], "COMMUNITY");
    assert_eq!(pod["mounts"], serde_json::json!({"persistent": {"size": 20, "path": "/data"}}));
    assert_eq!(pod["restarts"]["policy"], "ON_FAILURE");
    assert!(pod.get("queue").is_none() && pod.get("stopAt").is_none(), "{pod}");
    // the RunPod key goes only to RunPod; the admin cookie only to the admin routes; the new key only to the check
    let expected = [
        "POST /runpod/v2/pods [Bearer rp-SECRETKEY]",
        "GET /abc123/api/auth/status",
        "POST /abc123/api/auth/login",
        "GET /abc123/api/auth/admin/users [session=admin]",
        "DELETE /abc123/api/auth/admin/users/u1 [session=admin]",
        "POST /abc123/api/auth/admin/invites [session=admin]",
        "POST /abc123/api/auth/register",
        "POST /abc123/api/auth/api-keys [session=user]",
        "GET /abc123/v1/models [Bearer lai-NEWKEY]",
    ];
    let heads: Vec<String> = requests.iter().map(|r| r.split(" {").next().unwrap().trim_end().to_string()).collect();
    assert_eq!(heads, expected);
    let register = request_body(&requests, "POST /abc123/api/auth/register");
    assert_eq!((&register["email"], &register["inviteCode"]), (&"mwpipe@mwpipe.invalid".into(), &"INVITE".into()));
    assert_eq!(register["password"].as_str().map(str::len), Some(64));
    assert_eq!(fs::read_to_string(dir.path().join("keys")).unwrap(), "other=x\nrunpod=lai-NEWKEY\n");
    let mode = fs::metadata(dir.path().join("keys")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let config = fs::read_to_string(dir.path().join("voices.toml")).unwrap();
    assert!(config.contains("/abc123/v1\"\nname = \"runpod\"\n") && !config.contains("old111"), "{config}");
    let all = format!("{}{}", String::from_utf8_lossy(&output.stdout), stderr(&output));
    for secret in ["lai-NEWKEY", "rp-SECRETKEY", PASSWORD, "INVITE"] {
        assert!(!all.contains(secret), "{all}");
    }
}

#[rstest]
#[case::queue_on_secure(&["--cloud", "SECURE", "--wait"], &[("POST /runpod/v2/pods", 202, r#"{"id":"q1"}"#)])]
#[case::network_volume(&["--cloud", "SECURE", "--network-volume", "nv1", "--stop-after", "1.5"], &[])]
fn runpod_localai_waits_in_the_queue_or_uses_a_network_volume(
    #[case] args: &[&str],
    #[case] instead: &[(&str, u16, &str)],
) {
    let mut all = vec!["--template", "tpl1"];
    all.extend(args);
    all.push("NVIDIA RTX A4000");
    let (output, requests, _dir) = runpod_localai(&all, &[], instead);
    assert!(output.status.success(), "{}", stderr(&output));
    let pod = request_body(&requests, "POST /runpod/v2/pods");
    assert_eq!(pod["cloud"], "SECURE");
    if instead.is_empty() {
        assert!(pod.get("queue").is_none() && pod["stopAt"].is_string(), "{pod}");
        assert_eq!(pod["mounts"]["network"][0], serde_json::json!({"volumeId": "nv1", "path": "/data"}));
        assert_eq!(pod["dataCenterIds"], serde_json::json!(["EUR-IS-1"]));
    } else {
        assert_eq!(pod["queue"], serde_json::json!({}));
        assert!(pod.get("restarts").is_none(), "{pod}");
        assert!(requests.iter().any(|r| r.starts_with("GET /runpod/v2/queued-pods/q1")), "{requests:?}");
    }
    assert!(requests.iter().any(|r| r.starts_with("GET /abc123/v1/models")), "{requests:?}");
}

#[test]
fn runpod_localai_stops_the_pod_after_the_given_hours() {
    let now = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let before = now();
    let (output, requests, _dir) = runpod_localai(&["--template", "t", "--stop-after", "1.5", "G"], &[], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stop = request_body(&requests, "POST /runpod/v2/pods")["stopAt"].as_str().unwrap().to_string();
    let stop = chrono_free_seconds(&stop);
    assert!((before + 5400..=now() + 5400).contains(&stop), "{stop} {before}");
}

/// Seconds since 1970 of a time "YYYY-MM-DDTHH:MM:SSZ" (UTC), without a date crate.
fn chrono_free_seconds(time: &str) -> u64 {
    let n = |range: std::ops::Range<usize>| time[range].parse::<i64>().unwrap();
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    (days * 86400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19)) as u64
}

#[rstest]
#[case::community_tries_again(&["--wait"], 2, true)]
#[case::community_without_wait(&[], 1, false)]
#[case::secure_without_queue(&["--cloud", "SECURE"], 1, false)]
fn runpod_localai_tries_again_when_no_community_gpu_is_free(
    #[case] args: &[&str],
    #[case] tries: usize,
    #[case] success: bool,
) {
    let mut all = vec!["--template", "tpl1"];
    all.extend(args);
    all.push("NVIDIA RTX A4000");
    let (output, requests, _dir) = runpod_localai(&all, &[("POST /runpod/v2/pods", 400, BUSY)], &[]);
    assert_eq!(output.status.success(), success, "{}", stderr(&output));
    assert_eq!(requests.iter().filter(|r| r.starts_with("POST /runpod/v2/pods ")).count(), tries, "{requests:?}");
}

#[test]
fn runpod_localai_sets_up_an_existing_pod_without_a_new_one() {
    let (output, requests, _dir) = runpod_localai(&["--pod", "abc123"], &[], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!requests.iter().any(|r| r.contains("/runpod/")), "{requests:?}");
    assert!(requests.iter().any(|r| r.starts_with("POST /abc123/api/auth/api-keys")), "{requests:?}");
}

#[rstest]
#[case::no_template(&["NVIDIA RTX A4000"], &[], "needs --template", 2)]
#[case::network_on_community(&["--template", "t", "--network-volume", "nv1", "G"], &[], "needs --cloud SECURE", 2)]
#[case::queue_with_stop(&["--template", "t", "--cloud", "SECURE", "--wait", "--stop-after", "2", "G"], &[], "does not take --stop-after", 2)]
#[case::gpu_and_pod(&["--pod", "abc123", "G"], &[], "not both", 2)]
#[case::small_volume(&["--template", "t", "--volume", "5", "G"], &[], "10 GB or more", 2)]
#[case::bad_hours(&["--template", "t", "--stop-after", "-1", "G"], &[], "--stop-after", 2)]
#[case::no_gpu_free(&["--template", "t", "G"], &[("POST /runpod/v2/pods", 400, BUSY)], "no longer any instances", 1)]
#[case::bad_template(&["--template", "t", "G"], &[("POST /runpod/v2/pods", 404, r#"{"detail":"template not found: \"t\"","status":404,"title":"Not Found"}"#)], "template not found", 1)]
#[case::open_localai(&["--pod", "abc123"], &[("GET /abc123/api/auth/status", 200, r#"{"authEnabled":false,"hasUsers":false}"#)], "no user authentication", 1)]
#[case::refused_by_the_proxy(&["--pod", "abc123"], &[("GET /abc123/api/auth/status", 403, CLOUDFLARE_1010)], "LocalAI is not ready: HTTP 403: The site owner has blocked access", 1)]
#[case::not_started(&["--pod", "abc123"], &[("GET /abc123/api/auth/status", 0, "")], "did not start", 1)]
#[case::not_admin(&["--pod", "abc123"], &[("POST /abc123/api/auth/login", 200, r#"{"user":{"role":"user"}}"#)], "is not an admin", 1)]
#[case::wrong_password(&["--pod", "abc123"], &[("POST /abc123/api/auth/login", 401, r#"{"error":"invalid email or password"}"#)], "invalid email or password", 1)]
#[case::key_without_models(&["--pod", "abc123"], &[("GET /abc123/v1/models", 401, r#"{"error":"unauthorized"}"#)], "does not give the models", 1)]
fn runpod_localai_stops_on_errors(
    #[case] args: &[&str],
    #[case] instead: &[(&str, u16, &str)],
    #[case] message: &str,
    #[case] code: i32,
) {
    let (output, requests, dir) = runpod_localai(args, &[], instead);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    assert!(stderr(&output).contains(message), "{}", stderr(&output));
    assert_eq!(requests.is_empty(), code == 2, "usage errors make no request: {requests:?}");
    assert_eq!(fs::read_to_string(dir.path().join("keys")).unwrap(), "other=x\nrunpod=OLDKEY\n");
}
