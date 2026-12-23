//! Tests for `scripts/runpod-audio-cpp.py`, with a fake HTTP server for RunPod and the pod.

use std::fs;
use std::process::{Command, Output, Stdio};

use rstest::rstest;

use super::compose::yaml;
use super::fake_http::{BUSY, FakeHttp, OLD_CONFIG, request_body};
use super::{python, read, sha256_hex, stderr};

const MODELS: &str = "GET /abc123/v1/models";

/// Run the script against the fake server. The answers in `instead` replace the default answers of the same route.
fn runpod_audio_cpp(args: &[&str], instead: &[(&str, u16, &str)]) -> (Output, Vec<String>, tempfile::TempDir) {
    let (output, server, dir) = run(args, instead);
    (output, server.requests(), dir)
}

fn run(args: &[&str], instead: &[(&str, u16, &str)]) -> (Output, FakeHttp, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let defaults = [
        ("POST /runpod/v2/pods", 201, r#"{"id":"abc123"}"#),
        ("DELETE /runpod/v2/pods/abc123", 204, ""),
        ("GET /abc123/health", 200, r#"{"status":"ok"}"#),
        (MODELS, 401, r#"{"error":"the key is missing or not correct"}"#),
    ];
    let kept = defaults.iter().filter(|(route, _, _)| !instead.iter().any(|(r, _, _)| r == route));
    let server = FakeHttp::start(kept.chain(instead).map(|(r, c, b)| (r.to_string(), *c, b.to_string())).collect());
    let path = |name: &str| dir.path().join(name).display().to_string();
    let (keys, config) = (path("keys"), path("voices.toml"));
    fs::write(&keys, "other=x\nrunpod=OLDKEY\n").unwrap();
    fs::write(&config, OLD_CONFIG).unwrap();
    let env = [
        ("RUNPOD_API_URL", &*format!("{}/runpod", server.url)),
        ("AUDIO_CPP_URL", &*format!("{}/{{pod}}", server.url)),
        ("TTS_KEY_FILE", &*keys),
        ("VOICES_CONFIG", &*config),
        ("RUNPOD_API_KEY", "rp-SECRETKEY"),
        ("RUNPOD_LOCALAI_INTERVAL", "0"),
        ("RUNPOD_LOCALAI_RETRY", "0"),
        ("RUNPOD_LOCALAI_TIMEOUT", "0"),
    ];
    let output = python("scripts/runpod-audio-cpp.py", args, &env);
    (output, server, dir)
}

#[test]
fn makes_a_pod_that_knows_only_the_hash_of_the_key() {
    let (output, requests, dir) = runpod_audio_cpp(&["NVIDIA RTX A4000"], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let keys = fs::read_to_string(dir.path().join("keys")).unwrap();
    let key = keys.strip_prefix("other=x\nrunpod=").unwrap().trim_end();
    assert!(key.len() >= 43, "256 random bits");

    let pod = request_body(&requests, "POST /runpod/v2/pods");
    assert_eq!(pod["env"]["MWPIPE_TTS_KEY_SHA256"], sha256_hex(key.as_bytes()));
    assert!(!pod.to_string().contains(key));
    assert_eq!(pod["ports"], serde_json::json!(["8080/http"]), "no SSH, and not the port of audio.cpp");
    let image = pod["image"].as_str().unwrap();
    assert!(image.contains("-cuda12@sha256:") && read("compose.yaml").contains(image), "{image}");
    // the server without the gate never gets the key of RunPod, and the check without a key has no key
    let heads: Vec<&str> = requests.iter().map(|r| r.split(" {").next().unwrap().trim_end()).collect();
    let health = format!("GET /abc123/health [Bearer {key}]");
    assert_eq!(heads, ["POST /runpod/v2/pods [Bearer rp-SECRETKEY]", &health, MODELS]);

    let config = fs::read_to_string(dir.path().join("voices.toml")).unwrap();
    assert!(config.contains("/abc123/v1\"\nname = \"runpod\"\n"), "{config}");
    let all = format!("{}{}", String::from_utf8_lossy(&output.stdout), stderr(&output));
    assert!(!all.contains(key) && !all.contains("rp-SECRETKEY"), "{all}");
}

/// The entrypoint of the pod writes the two files of the repository and starts the gate.
#[test]
fn the_entrypoint_starts_the_files_of_the_repository() {
    let (_, requests, _dir) = runpod_audio_cpp(&["G"], &[]);
    let pod = request_body(&requests, "POST /runpod/v2/pods");
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().display().to_string();
    let command = pod["entrypoint"][2].as_str().unwrap();
    // the pod starts the server with the same arguments as the service of compose.yaml
    let service = yaml("compose.yaml")["services"]["tts-cuda"]["command"].clone();
    let arguments: Vec<&str> = service.as_vec().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    let end = format!("&& cd /app && exec python3 -I /tmp/gate.py sh /tmp/start.sh {}", arguments.join(" "));
    assert!(command.ends_with(&end), "{command}");
    let command = command.replace("/tmp", &work).replace("/app", &work).replace("exec python3", "echo");
    let output = Command::new("sh")
        .args(["-c", &command])
        .envs(["MWPIPE_START", "MWPIPE_GATE"].map(|name| (name, pod["env"][name].as_str().unwrap())))
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(output.status.success());
    for name in ["start.sh", "gate.py"] {
        assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), read(&format!("docker/tts/{name}")), "{name}");
    }
}

/// A security control: the script does not leave a pod that anyone can use.
#[rstest]
#[case::open(&[(MODELS, 200, "{}")], true)]
#[case::always_a_proxy_error(&[(MODELS, 502, "")], true)]
#[case::proxy_error_once(&[(MODELS, 502, ""), (MODELS, 401, "")], false)]
fn deletes_a_pod_that_does_not_refuse_a_request_without_the_key(
    #[case] instead: &[(&str, u16, &str)],
    #[case] deleted: bool,
) {
    let (output, requests, dir) = runpod_audio_cpp(&["G"], instead);
    assert_eq!(output.status.success(), !deleted, "{}", stderr(&output));
    assert_eq!(requests.iter().any(|r| r.starts_with("DELETE /runpod/v2/pods/abc123 ")), deleted, "{requests:?}");
    let keys = fs::read_to_string(dir.path().join("keys")).unwrap();
    assert_eq!(keys == "other=x\nrunpod=OLDKEY\n", deleted);
}

#[rstest]
#[case::no_gpu(&[], &[], "GPU", 2)]
#[case::queue_with_stop(&["--cloud", "SECURE", "--wait", "--stop-after", "2", "G"], &[], "does not take --stop-after", 2)]
#[case::no_gpu_free(&["G"], &[("POST /runpod/v2/pods", 400, BUSY)], "no longer any instances", 1)]
#[case::not_started(&["G"], &[("GET /abc123/health", 503, "")], "the pod abc123 still runs", 1)]
#[case::other_key(&["G"], &[("GET /abc123/health", 401, "")], "refuses the new key", 1)]
#[case::not_deleted(&["G"], &[(MODELS, 200, "{}"), ("DELETE /runpod/v2/pods/abc123", 500, "")], "delete it NOW", 1)]
fn stops_on_errors(
    #[case] args: &[&str],
    #[case] instead: &[(&str, u16, &str)],
    #[case] message: &str,
    #[case] code: i32,
) {
    let (output, _, dir) = runpod_audio_cpp(args, instead);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    assert!(stderr(&output).contains(message), "{}", stderr(&output));
    assert_eq!(fs::read_to_string(dir.path().join("keys")).unwrap(), "other=x\nrunpod=OLDKEY\n");
}

const PODS: &str = "POST /runpod/v2/pods";

/// The pod can exist although its answer is lost. The second request has the same Idempotency-Key, thus RunPod gives
/// the same pod.
#[rstest]
#[case::lost_one_time(&["G"], &[(PODS, 0, ""), (PODS, 201, r#"{"id":"abc123"}"#)], 2, true)]
#[case::always_lost(&["G"], &[(PODS, 0, "")], 4, false)]
#[case::wait(&["--wait", "G"], &[(PODS, 0, ""), (PODS, 400, BUSY), (PODS, 201, r#"{"id":"abc123"}"#)], 3, true)]
fn a_lost_answer_does_not_make_a_second_pod(
    #[case] args: &[&str],
    #[case] instead: &[(&str, u16, &str)],
    #[case] count: usize,
    #[case] success: bool,
) {
    let (output, server, _dir) = run(args, instead);
    assert_eq!(output.status.success(), success, "{}", stderr(&output));
    assert_eq!(stderr(&output).contains("Look in the RunPod console"), !success);
    let requests = server.requests();
    let pods: Vec<_> = requests.iter().filter(|r| r.starts_with("POST /runpod/v2/pods ")).collect();
    let keys = server.idempotency_keys.lock().unwrap();
    assert_eq!((pods.len(), keys.len()), (count, count));
    assert!(pods.iter().all(|p| *p == pods[0]) && keys.iter().all(|k| *k == keys[0]), "{pods:?} {keys:?}");
}

/// RunPod does not accept an Idempotency-Key with its queue. Thus the script does not send the request again.
#[test]
fn the_queue_has_no_second_request() {
    let (output, server, _dir) = run(&["--cloud", "SECURE", "--wait", "G"], &[(PODS, 0, "")]);
    assert!(stderr(&output).contains("Look in the RunPod console"), "{}", stderr(&output));
    assert_eq!(server.requests().len(), 1);
    assert!(server.idempotency_keys.lock().unwrap().is_empty());
}

/// A security control: a redirect does not send the key to a different server.
#[rstest]
#[case::runpod(PODS)]
#[case::pod("GET /abc123/health")]
fn a_redirect_does_not_get_the_key(#[case] route: &str) {
    let other = FakeHttp::start(vec![("GET /x".into(), 200, "{}".into())]);
    let (output, _, _dir) = runpod_audio_cpp(&["G"], &[(route, 302, &format!("{}/x", other.url))]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(other.requests().is_empty(), "{:?}", other.requests());
}
