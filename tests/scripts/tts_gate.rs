//! Tests for `docker/tts/gate.py`: the real gate in front of a fake audio.cpp.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rstest::rstest;

use super::fake_http::FakeHttp;
use super::{read, root, sha256_hex, stderr};

const KEY: &str = "test-only-key";

/// The gate with the arguments `args`. It listens only on this computer: with the default address 0.0.0.0, the firewall
/// of macOS asks the user to permit incoming connections.
fn gate(args: &[&str]) -> Command {
    let mut command = Command::new("python3");
    command.arg("-I").arg(root("docker/tts/gate.py")).args(args).env("GATE_HOST", "127.0.0.1");
    command
}

struct Gate {
    process: Child,
    port: u16,
    server: FakeHttp,
}

impl Gate {
    fn start() -> Self {
        let routes = [
            ("GET /health", 200, "ok"),
            ("POST /v1/audio/speech", 200, "RIFF"),
            ("GET /secret", 200, "x"),
            ("POST /v1/tasks/batch", 200, "data: x"),
        ];
        let server = FakeHttp::start(routes.iter().map(|(r, c, b)| (r.to_string(), *c, b.to_string())).collect());
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // `cat` is the command that the gate starts: it stops when the test closes its input
        let process = gate(&["cat"])
            .env("GATE_PORT", port.to_string())
            .env("GATE_SERVER_PORT", server.url.rsplit(':').next().unwrap())
            .env("GATE_HEADER_TIME", "1")
            .env("GATE_MAX_CONNECTIONS", "20")
            .env("MWPIPE_TTS_KEY_SHA256", sha256_hex(KEY.as_bytes()))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        assert!(ready, "the gate did not start");
        Gate { process, port, server }
    }

    /// Send a raw request, and return the status and the body.
    fn send(&self, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        if answer.is_empty() {
            return (0, answer);
        }
        let status = answer.split(' ').nth(1).unwrap_or_else(|| panic!("{answer}")).parse().unwrap();
        (status, answer.split_once("\r\n\r\n").unwrap().1.to_string())
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}

#[test]
fn a_request_with_the_key_goes_to_the_server_without_the_key() {
    let gate = Gate::start();
    let request = format!(
        "POST /v1/audio/speech HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {KEY}\r\nCookie: a=b\r\nContent-Length: 2\r\n\r\n{{}}"
    );
    assert_eq!(gate.send(&request), (200, "RIFF".to_string()));
    assert_eq!(gate.server.requests(), ["POST /v1/audio/speech {}"], "no key and no cookie");
}

const CLIP: &str = r#""voice_ref":{"type":"base64","data":"UklG"}"#;

/// The body of a speech request: audio.cpp gets a new body with the permitted fields.
#[rstest]
#[case::fields_of_mwpipe(&format!(r#"{{"model":"omnivoice","input":"é","voice":"v","response_format":"wav","language":"en","reference_text":"t",{CLIP}}}"#), 200)]
#[case::numbers(r#"{"input":"a","speed":1.5,"seed":7}"#, 200)]
#[case::path(r#"{"input":"a","voice_ref":"/etc/passwd"}"#, 400)]
#[case::path_object(r#"{"input":"a","voice_ref":{"type":"path","path":"/etc/passwd"}}"#, 400)]
#[case::path_and_data(r#"{"voice_ref":{"type":"base64","data":"UklG","path":"/etc/passwd"}}"#, 400)]
#[case::path_as_escape(r#"{"voice\u005fref":"/etc/passwd"}"#, 400)]
#[case::options(r#"{"input":"a","options":{"source_audio":"/etc/passwd"}}"#, 400)]
#[case::list(r#"{"input":["a"]}"#, 400)]
#[case::null(r#"{"input":null}"#, 400)]
#[case::not_an_object("[]", 400)]
#[case::not_json("{", 400)]
#[case::infinite(r#"{"speed":1e999}"#, 400)]
fn the_gate_checks_the_fields_of_a_speech_request(#[case] body: &str, #[case] status: u16) {
    let gate = Gate::start();
    let answer = gate.send(&speech(body));
    assert_eq!(answer.0, status, "{}", answer.1);
    let requests = gate.server.requests();
    assert_eq!(requests.len(), usize::from(status == 200), "{requests:?}");
    if status == 200 {
        let sent = requests[0].strip_prefix("POST /v1/audio/speech ").unwrap();
        let [sent, expected] = [sent, body].map(|text| serde_json::from_str::<serde_json::Value>(text).unwrap());
        assert_eq!(sent, expected);
    }
}

/// The gate accepts each batch that mwpipe can make.
#[test]
fn the_gate_and_mwpipe_have_the_same_limit_for_a_batch() {
    let (gate, config) = (read("docker/tts/gate.py"), read("src/voices/config.rs"));
    assert!(gate.contains("\nMAX_LINES = 64 "));
    assert!(config.contains("const MAX_BATCH: usize = 64;"));
}

/// The body of a batch: each line has the checks of a speech request.
#[rstest]
#[case::fields_of_mwpipe(&format!(r#"{{"text":"a","language":"en","reference_text":"t","options":{{"seed":"7"}},{CLIP}}}"#), 200)]
#[case::path(r#"{"text":"a","voice_ref":"/etc/passwd"}"#, 400)]
#[case::path_in_options(r#"{"text":"a","options":{"voice_ref":"/etc/passwd"}}"#, 400)]
#[case::clip_in_options(&format!(r#"{{"text":"a","options":{{{CLIP}}}}}"#), 400)]
#[case::other_option(r#"{"text":"a","options":{"source_audio":"/etc/passwd"}}"#, 400)]
#[case::other_field(r#"{"text":"a","audio":"/etc/passwd"}"#, 400)]
#[case::artifacts(r#"{"text":"a","artifacts":[{"path":"/etc/passwd"}]}"#, 400)]
#[case::options_not_an_object(r#"{"text":"a","options":[]}"#, 400)]
#[case::not_an_object(r#""a""#, 400)]
fn the_gate_checks_each_line_of_a_batch(#[case] line: &str, #[case] status: u16) {
    let gate = Gate::start();
    // the bad line is the second line
    let body = format!(r#"{{"model":"omnivoice","requests":[{{"text":"good"}},{line}]}}"#);
    let answer = gate.send(&post("/v1/tasks/batch", &body));
    assert_eq!(answer.0, status, "{}", answer.1);
    let sent = gate.server.requests();
    assert_eq!(sent.len(), usize::from(status == 200), "{sent:?}");
}

#[rstest]
#[case::most_lines(r#"{"model":"m","requests":[LINES]}"#, 64, 200)]
#[case::too_many_lines(r#"{"model":"m","requests":[LINES]}"#, 65, 400)]
#[case::no_lines(r#"{"model":"m","requests":[]}"#, 0, 400)]
#[case::no_list(r#"{"model":"m","requests":{}}"#, 0, 400)]
#[case::no_model(r#"{"requests":[LINES]}"#, 1, 400)]
#[case::other_field(r#"{"model":"m","requests":[LINES],"x":1}"#, 1, 400)]
#[case::a_speech_request(r#"{"model":"m","input":"a"}"#, 0, 400)]
fn the_gate_checks_a_batch(#[case] body: &str, #[case] lines: usize, #[case] status: u16) {
    let gate = Gate::start();
    let body = body.replace("LINES", &vec![r#"{"text":"a"}"#; lines].join(","));
    assert_eq!(gate.send(&post("/v1/tasks/batch", &body)).0, status);
}

/// Two JSON parsers can select a different value. Thus audio.cpp gets only the value that the gate examined.
#[test]
fn a_field_that_occurs_two_times_is_sent_one_time() {
    let gate = Gate::start();
    assert_eq!(gate.send(&speech(&format!(r#"{{"voice_ref":"/etc/passwd",{CLIP}}}"#))).0, 200);
    let requests = gate.server.requests();
    assert!(!requests[0].contains("passwd") && requests[0].contains("UklG"), "{requests:?}");
}

#[test]
fn a_very_deep_body_is_refused() {
    let gate = Gate::start();
    let body = "[".repeat(200_000);
    assert_eq!(gate.send(&speech(&body)).0, 400);
}

fn speech(body: &str) -> String {
    post("/v1/audio/speech", body)
}

fn post(path: &str, body: &str) -> String {
    let length = body.len();
    format!("POST {path} HTTP/1.1\r\nAuthorization: Bearer {KEY}\r\nContent-Length: {length}\r\n\r\n{body}")
}

/// A client without the key cannot keep its connection open with one byte after the other.
#[rstest]
#[case::headers("GET /health HTTP/1.1\r\nX: ")]
#[case::body("POST /v1/audio/speech HTTP/1.1\r\nContent-Length: 1000\r\n\r\n")]
fn a_slow_client_without_the_key_loses_its_connection(#[case] start: &str) {
    let gate = Gate::start();
    let mut stream = TcpStream::connect(("127.0.0.1", gate.port)).unwrap();
    stream.write_all(start.as_bytes()).unwrap();
    // the limit is 1 s in the tests: without it, these 5 s of data keep the connection open
    let closed = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        stream.write_all(b"x").is_err()
    });
    assert!(closed);
}

/// The number of connections has a limit, and the places become free again.
#[test]
fn the_gate_limits_the_connections() {
    let gate = Gate::start();
    let request = format!("GET /health HTTP/1.1\r\nAuthorization: Bearer {KEY}\r\n\r\n");
    let idle: Vec<_> = (0..20).map(|_| TcpStream::connect(("127.0.0.1", gate.port)).unwrap()).collect();
    let mut stream = TcpStream::connect(("127.0.0.1", gate.port)).unwrap();
    let mut answer = Vec::new();
    // no answer: the connection closes, possibly with a reset
    let _ = stream.read_to_end(&mut answer);
    assert!(answer.is_empty());
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(gate.send(&request).0, 200, "the idle clients lost their connections");
    drop(idle);
}

/// The security controls: these requests do not come to audio.cpp.
#[rstest]
#[case::no_key("GET /health", "", 401)]
#[case::other_key("GET /health", "Authorization: Bearer other\r\n", 401)]
#[case::empty_key("GET /health", "Authorization: Bearer \r\n", 401)]
#[case::the_hash_is_not_the_key("GET /health", "Authorization: Bearer {hash}\r\n", 401)]
#[case::http_0_9("GET /health\r\nAuthorization: Bearer {key}\r\nX:", "", 0)]
#[case::other_scheme("GET /health", "Authorization: Basic {key}\r\n", 401)]
#[case::two_keys("GET /health", "Authorization: Bearer {key}\r\nAuthorization: Bearer other\r\n", 401)]
#[case::other_route_without_key("GET /secret", "", 401)]
#[case::other_route("GET /secret", "Authorization: Bearer {key}\r\n", 404)]
#[case::other_method("POST /health", "Authorization: Bearer {key}\r\n", 404)]
#[case::query("GET /health?x=1", "Authorization: Bearer {key}\r\n", 404)]
#[case::path_with_dots("GET /health/../secret", "Authorization: Bearer {key}\r\n", 404)]
#[case::method_without_a_route("DELETE /health", "Authorization: Bearer {key}\r\n", 501)]
#[case::too_large("POST /v1/audio/speech", "Authorization: Bearer {key}\r\nContent-Length: 33554433\r\n", 413)]
#[case::bad_length("POST /v1/audio/speech", "Authorization: Bearer {key}\r\nContent-Length: -1\r\n", 413)]
#[case::two_lengths(
    "POST /v1/audio/speech",
    "Authorization: Bearer {key}\r\nContent-Length: 0\r\nContent-Length: 5\r\n",
    413
)]
#[case::chunked("POST /v1/audio/speech", "Authorization: Bearer {key}\r\nTransfer-Encoding: chunked\r\n", 413)]
fn the_gate_refuses(#[case] route: &str, #[case] headers: &str, #[case] status: u16) {
    let gate = Gate::start();
    let headers = headers.replace("{key}", KEY).replace("{hash}", &sha256_hex(KEY.as_bytes()));
    assert_eq!(gate.send(&format!("{route} HTTP/1.1\r\nHost: x\r\n{headers}\r\n")).0, status);
    assert!(gate.server.requests().is_empty(), "{:?}", gate.server.requests());
}

/// The gate has no open mode: without a correct hash, it does not start, and it does not start the server.
#[rstest]
fn the_gate_does_not_start_without_a_hash(#[values("", "abc", "{{ RUNPOD_SECRET_x }}")] hash: &str) {
    let output = gate(&["echo", "started"]).env("MWPIPE_TTS_KEY_SHA256", hash).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

/// The server gets a local address, and the gate stops with an error when the server stops.
#[test]
fn the_server_listens_only_in_the_pod() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let output = gate(&["sh", "-c", "echo $TTS_HOST:$TTS_PORT"])
        .env("GATE_PORT", port.to_string())
        .env("MWPIPE_TTS_KEY_SHA256", sha256_hex(KEY.as_bytes()))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "127.0.0.1:8081\n");
    assert!(stderr(&output).contains(&format!("listening on 127.0.0.1:{port}")), "{}", stderr(&output));
}

/// On a pod, the gate must listen for other computers. The test does not start it with this address (see `gate`).
#[test]
fn the_gate_listens_for_other_computers_by_default() {
    assert!(read("docker/tts/gate.py").contains(r#"HOST = os.environ.get("GATE_HOST", "0.0.0.0")"#));
}
