//! Tests for `docker/localai/`: the guard script of the LocalAI image, and the pins of the image.

use std::fs;
use std::process::Output;

use regex::Regex;
use rstest::rstest;

use super::{PASSWORD, executable, read, root, sh, stderr};

const NEW_DB: &str = r#"{"authEnabled":true,"hasUsers":false}"#;
const OLD_DB: &str = r#"{"authEnabled":true,"hasUsers":true}"#;
const ADMIN: &str = r#"{"user":{"role":"admin"}}"#;
const USER: &str = r#"{"user":{"role":"user"}}"#;
/// An answer of LocalAI 5.2.0 (HTTP 400).
const WEAK: &str = r#"{"error":"password is too easy to guess","error_code":"password_too_weak","overridable":true}"#;

/// The answers of the fake LocalAI. `None` makes curl fail (HTTP error or no connection).
#[derive(Clone, Copy)]
struct Answers {
    status: Option<&'static str>,
    register: Option<&'static str>,
    login: Option<&'static str>,
}

const NEW_ADMIN: Answers = Answers { status: Some(NEW_DB), register: Some(ADMIN), login: Some(ADMIN) };
const KNOWN_ADMIN: Answers = Answers { status: Some(OLD_DB), register: None, login: Some(ADMIN) };

/// Run the guard with a fake curl and a fake entrypoint. Returns the output and the log of both fakes.
fn guard(answers: Answers, env: &[(&str, &str)]) -> (Output, String) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    let log = dir.path().join("log");
    // curl: log the path and the body (stdin), and give the answer for the path. As the real LocalAI, it answers
    // the status only after the start on 127.0.0.1.
    executable(
        &bin.join("curl"),
        "#!/bin/sh\nfor a; do url=$a; done\npath=${url#http://127.0.0.1:*/}\nbody=\n\
         case \" $* \" in *' @- '*) body=$(cat);; esac\nprintf 'curl %s %s\\n' \"$path\" \"$body\" >> \"$FAKE_LOG\"\n\
         [ \"$path\" = api/auth/status ] && for _ in $(seq 500); do grep -q '^start 127' \"$FAKE_LOG\" 2>/dev/null && break; \
         sleep 0.01; done\n\
         case $path in api/auth/status) a=$FAKE_STATUS;; api/auth/register) a=$FAKE_REGISTER;; \
         api/auth/login) a=$FAKE_LOGIN;; esac\n[ -n \"$a\" ] || exit 22\nprintf '%s' \"$a\"\n",
    );
    // The entrypoint of LocalAI: the start on 127.0.0.1 runs until the guard stops it.
    let entrypoint = bin.join("entrypoint");
    executable(
        &entrypoint,
        "#!/bin/sh\nprintf 'start %s auth=%s mode=%s args=%s secrets=%s\\n' \"$LOCALAI_ADDRESS\" \"$LOCALAI_AUTH\" \
         \"$LOCALAI_REGISTRATION_MODE\" \"$*\" \"$(env | grep -c BOOTSTRAP_)\" >> \"$FAKE_LOG\"\n\
         case $LOCALAI_ADDRESS in 127.0.0.1:*) exec sleep 30;; esac\n",
    );
    let (log_path, entry) = (log.display().to_string(), entrypoint.display().to_string());
    let mut all = vec![
        ("FAKE_LOG", log_path.as_str()),
        ("FAKE_STATUS", answers.status.unwrap_or("")),
        ("FAKE_REGISTER", answers.register.unwrap_or("")),
        ("FAKE_LOGIN", answers.login.unwrap_or("")),
        ("LOCALAI_GUARD_ENTRYPOINT", entry.as_str()),
        ("LOCALAI_GUARD_INTERVAL", "0"),
        ("LOCALAI_GUARD_TIMEOUT", "0"),
        ("LOCALAI_ADDRESS", "0.0.0.0:8080"),
        ("BOOTSTRAP_ADMIN_EMAIL", "owner@example.test"),
        ("BOOTSTRAP_ADMIN_PASSWORD", PASSWORD),
    ];
    all.retain(|(name, _)| !env.iter().any(|(n, _)| n == name));
    all.extend(env.iter().copied().filter(|(_, value)| !value.is_empty()));
    let output = sh(&root("docker/localai/localai-guard.sh"), &["run", "--x"], &bin, &all, None);
    (output, fs::read_to_string(&log).unwrap_or_default())
}

const PUBLIC_START: &str = "start 0.0.0.0:8080 auth=true mode=invite args=run --x secrets=0";

#[test]
fn guard_registers_the_admin_on_a_new_database_and_then_starts_for_all_addresses() {
    let (output, log) = guard(NEW_ADMIN, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let credentials = format!(r#"{{"email":"owner@example.test","password":"{PASSWORD}","name":"admin"}}"#);
    // The start on 127.0.0.1 runs in the background, so its line can be anywhere before the second start.
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines.contains(&"start 127.0.0.1:8080 auth=true mode=invite args=run --x secrets=0"), "{log}");
    let curl: Vec<&str> = lines.iter().copied().filter(|l| l.starts_with("curl ")).collect();
    let expected = [
        "curl api/auth/status ".to_string(),
        format!("curl api/auth/register {credentials}"),
        format!("curl api/auth/login {credentials}"),
    ];
    assert_eq!(curl, expected);
    assert_eq!(lines.last(), Some(&PUBLIC_START));
}

#[test]
fn guard_signs_in_to_a_known_database_without_a_registration() {
    let (output, log) = guard(KNOWN_ADMIN, &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!log.contains("api/auth/register"));
    assert_eq!(log.lines().last(), Some(PUBLIC_START));
}

/// A security control: LocalAI is never started for other computers when the admin account is not certain.
#[rstest]
#[case::stranger_is_the_admin(Answers { login: Some(r#"{"error":"invalid email or password"}"#), ..KNOWN_ADMIN }, "BOOTSTRAP_ADMIN_*: invalid email or password.")]
#[case::login_fails(Answers { login: None, ..KNOWN_ADMIN }, "did not accept the admin account")]
#[case::account_is_no_admin(Answers { login: Some(USER), ..KNOWN_ADMIN }, "BOOTSTRAP_ADMIN_EMAIL is not an admin")]
#[case::new_account_is_no_admin(Answers { register: Some(USER), ..NEW_ADMIN }, "did not make the new account an admin")]
#[case::registration_fails(Answers { register: None, ..NEW_ADMIN }, "did not register")]
#[case::weak_password(Answers { register: Some(WEAK), ..NEW_ADMIN }, "admin account: (password_too_weak) password is too easy to guess")]
#[case::registration_without_message(Answers { register: Some("{}"), ..NEW_ADMIN }, "admin account: no error message")]
#[case::no_user_authentication(Answers { status: Some(r#"{"authEnabled":false,"hasUsers":true}"#), ..KNOWN_ADMIN }, "did not turn on user authentication")]
#[case::never_ready(Answers { status: None, ..KNOWN_ADMIN }, "was not ready")]
fn guard_stops_if_the_admin_account_is_not_certain(#[case] answers: Answers, #[case] message: &str) {
    let (output, log) = guard(answers, &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(message), "{}", stderr(&output));
    assert!(!log.contains("start 0.0.0.0"), "{log}");
}

/// A security control: wrong settings stop the guard before LocalAI starts.
#[rstest]
#[case::no_email(&[("BOOTSTRAP_ADMIN_EMAIL", "")], "BOOTSTRAP_ADMIN_EMAIL is empty")]
#[case::no_password(&[("BOOTSTRAP_ADMIN_PASSWORD", "")], "BOOTSTRAP_ADMIN_PASSWORD is empty")]
#[case::missing_runpod_secret(&[("BOOTSTRAP_ADMIN_PASSWORD", "{{ RUNPOD_SECRET_localai_admin_password }}")], "RunPod secret")]
#[case::short_password(&[("BOOTSTRAP_ADMIN_PASSWORD", "short-password-123")], "fewer than 20")]
#[case::long_password(&[("BOOTSTRAP_ADMIN_PASSWORD", "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1b")], "more than 72")]
#[case::quote_in_password(&[("BOOTSTRAP_ADMIN_PASSWORD", "test-only-password-0123456789\"")], "not permitted")]
#[case::bad_email(&[("BOOTSTRAP_ADMIN_EMAIL", "owner\"@example.test")], "not a valid email")]
#[case::email_without_at(&[("BOOTSTRAP_ADMIN_EMAIL", "owner.example.test")], "not a valid email")]
#[case::open_registration(&[("LOCALAI_REGISTRATION_MODE", "open")], "must be invite")]
#[case::no_local_auth(&[("LOCALAI_DISABLE_LOCAL_AUTH", "true")], "LOCALAI_DISABLE_LOCAL_AUTH must be false")]
#[case::no_port(&[("LOCALAI_ADDRESS", "0.0.0.0")], "must end with a port")]
#[case::gallery_model(&[("LOCALAI_MODELS", "omnivoice-cpp-hq")], "LOCALAI_MODELS has omnivoice-cpp-hq")]
#[case::gallery_model_in_a_list(&[("LOCALAI_MODELS", "whisper-1,omnivoice-cpp-hq")], "LOCALAI_MODELS has omnivoice-cpp-hq")]
fn guard_refuses_wrong_settings(#[case] env: &[(&str, &str)], #[case] message: &str) {
    let (output, log) = guard(NEW_ADMIN, env);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains(message), "{}", stderr(&output));
    assert_eq!(log, "", "LocalAI must not start");
}

#[rstest]
#[case::other_model("omnivoice-cpp-hq-2,kokoro", false)]
#[case::old_backend_on_the_volume("", true)]
fn guard_accepts_other_models_and_warns_about_an_old_backend(#[case] models: &str, #[case] old_backend: bool) {
    let backends = tempfile::tempdir().unwrap();
    if old_backend {
        fs::create_dir(backends.path().join("cuda12-omnivoice-cpp")).unwrap();
    }
    let path = backends.path().display().to_string();
    let (output, log) = guard(KNOWN_ADMIN, &[("LOCALAI_MODELS", models), ("LOCALAI_BACKENDS_PATH", &path)]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(log.lines().last(), Some(PUBLIC_START));
    let warned = String::from_utf8_lossy(&output.stdout).contains("replaces the pinned backend omnivoice-cpp");
    assert_eq!(warned, old_backend);
}

#[test]
fn guard_turns_on_user_authentication_and_uses_the_port_of_the_address() {
    let (output, log) = guard(KNOWN_ADMIN, &[("LOCALAI_AUTH", "false"), ("LOCALAI_ADDRESS", "0.0.0.0:9090")]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(log.contains("start 127.0.0.1:9090 auth=true mode=invite"), "{log}");
    assert!(log.ends_with("start 0.0.0.0:9090 auth=true mode=invite args=run --x secrets=0\n"), "{log}");
}

#[test]
fn localai_image_runs_the_guard_on_a_pinned_base() {
    let dockerfile = read("docker/localai/Dockerfile");
    let from =
        Regex::new(r"(?m)^FROM docker\.io/localai/localai:v[0-9.]+-gpu-nvidia-cuda-12@sha256:[0-9a-f]{64}$").unwrap();
    assert!(from.is_match(&dockerfile));
    assert!(dockerfile.contains(r#"ENTRYPOINT ["/usr/local/bin/localai-guard.sh"]"#));
    assert!(
        !Regex::new(r"BOOTSTRAP_ADMIN_\w+=").unwrap().is_match(&dockerfile),
        "the secrets come from RunPod, not from the image"
    );
}

/// The pins of the LocalAI image: one LocalAI version for the base image, the backend and the base config of the
/// model, and one Hugging Face commit for all model files. Renovate updates them (renovate.json5).
#[test]
fn localai_image_pins_one_version_of_localai_and_of_the_model() {
    let dockerfile = read("docker/localai/Dockerfile");
    let version = |re: &str, text: &str| Regex::new(re).unwrap().captures(text).map(|c| c[1].to_string());
    let base = version(
        r"(?m)^FROM docker\.io/localai/localai:(v[0-9.]+)-gpu-nvidia-cuda-12@sha256:[0-9a-f]{64}$",
        &dockerfile,
    );
    let backend = version(
        r"(?m)^COPY --from=docker\.io/localai/localai-backends:(v[0-9.]+)-gpu-nvidia-cuda-12-omnivoice-cpp@sha256:[0-9a-f]{64} / /var/lib/local-ai/backends/cuda12-omnivoice-cpp/$",
        &dockerfile,
    );
    assert!(base.is_some());
    assert_eq!(backend, base, "the backend must have the version of the base image");
    for env in [
        "LOCALAI_BACKENDS_SYSTEM_PATH=/var/lib/local-ai/backends",
        "LOCALAI_PRELOAD_MODELS_CONFIG=/etc/localai/mwpipe-models.yaml",
    ] {
        assert!(dockerfile.contains(env), "{env}");
    }
    let metadata: serde_json::Value =
        serde_json::from_str(&read("docker/localai/backends/cuda12-omnivoice-cpp/metadata.json")).unwrap();
    assert_eq!(metadata["alias"], "omnivoice-cpp");

    let models = read("docker/localai/models.yaml");
    let config = version(
        r"# renovate: datasource=github-tags depName=mudler/LocalAI\n  url: github:mudler/LocalAI/gallery/virtual\.yaml@(v[0-9.]+)\n",
        &models,
    );
    assert_eq!(config, base, "the base config of the model must have the version of the base image");
    let commit = version(
        r"# renovate: datasource=git-refs depName=omnivoice-gguf packageName=https://huggingface\.co/Serveurperso/OmniVoice-GGUF branch=main\n  # OMNIVOICE_GGUF_COMMIT=([0-9a-f]{40})\n",
        &models,
    )
    .expect("a git-refs pin for Renovate");
    let files = Regex::new(r"(?m)^      sha256: [0-9a-f]{64}\n      uri: huggingface://Serveurperso/OmniVoice-GGUF/[^@\s]+@([0-9a-f]{40})$").unwrap();
    let pinned: Vec<&str> = files.captures_iter(&models).map(|c| c.get(1).unwrap().as_str()).collect();
    assert_eq!(pinned, [commit.as_str(), commit.as_str()], "each file has a SHA-256 and the commit of the pin");
}
