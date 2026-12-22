//! Tests for `docker/tts/gate.py`: the real gate in front of a fake audio.cpp.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rstest::rstest;

use super::fake_http::FakeHttp;
use super::{root, sha256_hex};

const KEY: &str = "test-only-key";

struct Gate {
    process: Child,
    port: u16,
    server: FakeHttp,
}

impl Gate {
    fn start() -> Self {
        let routes = [("GET /health", 200, "ok"), ("POST /v1/audio/speech", 200, "RIFF"), ("GET /secret", 200, "x")];
        let server = FakeHttp::start(routes.iter().map(|(r, c, b)| (r.to_string(), *c, b.to_string())).collect());
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // `cat` is the command that the gate starts: it stops when the test closes its input
        let process = Command::new("python3")
            .args(["-I", root("docker/tts/gate.py").to_str().unwrap(), "cat"])
            .env("GATE_PORT", port.to_string())
            .env("GATE_SERVER_PORT", server.url.rsplit(':').next().unwrap())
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

/// The security controls: these requests do not come to audio.cpp.
#[rstest]
#[case::no_key("GET /health", "", 401)]
#[case::other_key("GET /health", "Authorization: Bearer other\r\n", 401)]
#[case::empty_key("GET /health", "Authorization: Bearer \r\n", 401)]
#[case::the_hash_is_not_the_key("GET /health", "Authorization: Bearer {hash}\r\n", 401)]
#[case::other_scheme("GET /health", "Authorization: Basic {key}\r\n", 401)]
#[case::two_keys("GET /health", "Authorization: Bearer {key}\r\nAuthorization: Bearer other\r\n", 401)]
#[case::other_route_without_key("GET /secret", "", 401)]
#[case::other_route("GET /secret", "Authorization: Bearer {key}\r\n", 404)]
#[case::other_method("POST /health", "Authorization: Bearer {key}\r\n", 404)]
#[case::query("GET /health?x=1", "Authorization: Bearer {key}\r\n", 404)]
#[case::path_with_dots("GET /health/../secret", "Authorization: Bearer {key}\r\n", 404)]
#[case::method_without_a_route("DELETE /health", "Authorization: Bearer {key}\r\n", 501)]
#[case::too_large("POST /v1/audio/speech", "Authorization: Bearer {key}\r\nContent-Length: 8388609\r\n", 413)]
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
    let output = Command::new("python3")
        .args(["-I", root("docker/tts/gate.py").to_str().unwrap(), "echo", "started"])
        .env("MWPIPE_TTS_KEY_SHA256", hash)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

/// The server gets a local address, and the gate stops with an error when the server stops.
#[test]
fn the_server_listens_only_in_the_pod() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let output = Command::new("python3")
        .args(["-I", root("docker/tts/gate.py").to_str().unwrap(), "sh", "-c", "echo $TTS_HOST:$TTS_PORT"])
        .env("GATE_PORT", port.to_string())
        .env("MWPIPE_TTS_KEY_SHA256", sha256_hex(KEY.as_bytes()))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "127.0.0.1:8081\n");
}
