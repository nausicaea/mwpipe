//! Tests for `mwpipe.sh`, with a fake `docker`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use rstest::rstest;

use super::{executable, read, root, sh, stderr};

/// `docker info` writes `$FAKE_INFO` (the runtime type); other commands are logged with the IDs.
const FAKE_DOCKER: &str = "#!/bin/sh\n[ \"$1\" = info ] && { printf \"%s\\n\" \"${FAKE_INFO:-}\"; exit 0; }\n\
    printf \"%s\\n\" \"$*\" >> \"$FAKE_LOG\"\nprintf \"PUID=%s PGID=%s\\n\" \"$PUID\" \"$PGID\" >> \"$FAKE_LOG\"\n";

fn id(flag: &str) -> String {
    String::from_utf8(Command::new("id").arg(flag).output().unwrap().stdout).unwrap().trim().to_string()
}

struct Wrapper {
    dir: tempfile::TempDir,
}

impl Wrapper {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("project")).unwrap();
        fs::copy(root("mwpipe.sh"), dir.path().join("project/mwpipe.sh")).unwrap();
        executable(&dir.path().join("bin/docker"), FAKE_DOCKER);
        Wrapper { dir }
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("docker.log")
    }

    fn with_env_file(self) -> Self {
        fs::write(self.project().join(".env"), "").unwrap();
        self
    }

    fn run(&self, args: &[&str], extra: &[(&str, &str)]) -> Output {
        let (log, home) = (self.log(), self.dir.path().display().to_string());
        let mut env = vec![("FAKE_LOG", log.to_str().unwrap()), ("HOME", home.as_str())];
        env.extend_from_slice(extra);
        sh(&self.project().join("mwpipe.sh"), args, &self.dir.path().join("bin"), &env, None)
    }

    fn log_text(&self) -> String {
        fs::read_to_string(self.log()).unwrap()
    }

    fn calls(&self) -> Vec<String> {
        self.log_text().lines().filter(|l| !l.starts_with("PUID=")).map(String::from).collect()
    }
}

#[test]
fn missing_env_file_is_an_error() {
    let w = Wrapper::new();
    let output = w.run(&["run"], &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("cp .env.example .env"));
    assert!(!w.log().exists());
}

#[rstest]
#[case::nexus("secrets/nexus_api_key")]
#[case::tts("secrets/tts_api_key")]
fn secret_file_is_created_private_and_empty(#[case] name: &str) {
    let w = Wrapper::new().with_env_file();
    assert!(w.run(&["run"], &[]).status.success());
    let secret = w.project().join(name);
    assert_eq!(fs::read_to_string(&secret).unwrap(), "");
    assert_eq!(fs::metadata(&secret).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn existing_secrets_are_not_changed_and_paths_can_be_set() {
    let w = Wrapper::new().with_env_file();
    let (nexus, tts) = (w.project().join("mykey"), w.project().join("ttskey"));
    fs::write(&nexus, "KEY").unwrap();
    fs::write(&tts, "TTS").unwrap();
    let vars = [("NEXUS_API_KEY_SECRET", nexus.to_str().unwrap()), ("TTS_API_KEY_SECRET", tts.to_str().unwrap())];
    assert!(w.run(&["run"], &vars).status.success());
    assert_eq!((fs::read_to_string(&nexus).unwrap(), fs::read_to_string(&tts).unwrap()), ("KEY".into(), "TTS".into()));
    assert!(!w.project().join("secrets").exists());
}

#[rstest]
#[case::default("TTS_REFERENCE_DIR", None, "references")]
#[case::set("TTS_REFERENCE_DIR", Some("refs/voices"), "refs/voices")]
#[case::designed_default("DESIGNED_VOICES_DIR", None, "designed-voices")]
#[case::designed_set("DESIGNED_VOICES_DIR", Some("my/voices"), "my/voices")]
#[case::preview_default("VOICE_PREVIEW_DIR", None, "voice-preview")]
#[case::preview_set("VOICE_PREVIEW_DIR", Some("my/preview"), "my/preview")]
fn voice_folders_are_created(#[case] name: &str, #[case] var: Option<&str>, #[case] expected: &str) {
    let w = Wrapper::new().with_env_file();
    let path = var.map(|v| w.project().join(v));
    let vars: Vec<(&str, &str)> = path.iter().map(|p| (name, p.to_str().unwrap())).collect();
    assert!(w.run(&["run"], &vars).status.success());
    assert!(w.project().join(expected).is_dir());
}

#[test]
fn default_passes_arguments_and_ids() {
    let w = Wrapper::new().with_env_file();
    assert!(w.run(&["run", "--dry-run", "a b"], &[]).status.success());
    assert_eq!(w.calls(), ["compose run --rm -T mwpipe run --dry-run a b"]);
    assert!(w.log_text().contains(&format!("PUID={} PGID={}", id("-u"), id("-g"))));
}

#[rstest]
#[case::short("-d")]
#[case::long("--detach")]
fn detach_keeps_the_ids_and_the_container(#[case] flag: &str) {
    let w = Wrapper::new().with_env_file();
    let output = w.run(&[flag, "voices", "--progress"], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(w.calls(), ["compose run -d -T mwpipe voices --progress"]);
    assert!(w.log_text().contains(&format!("PUID={} PGID={}", id("-u"), id("-g"))));
    assert!(stderr(&output).contains("docker logs -f"));
}

#[rstest]
#[case::docker(r#"["name=seccomp,profile=builtin","name=rootless","name=cgroupns"]"#)]
#[case::podman("true")]
fn rootless_docker_and_podman_use_container_root(#[case] info: &str) {
    let w = Wrapper::new().with_env_file();
    assert!(w.run(&["run"], &[("FAKE_INFO", info)]).status.success());
    assert!(w.log_text().contains("PUID=0 PGID=0"));
}

#[test]
fn ids_from_the_environment_are_kept() {
    let w = Wrapper::new().with_env_file();
    assert!(w.run(&["run"], &[("FAKE_INFO", "true"), ("PUID", "1234"), ("PGID", "5678")]).status.success());
    assert!(w.log_text().contains("PUID=1234 PGID=5678"));
}

#[test]
fn wrapper_uses_no_terminal_for_a_redirected_stdin_or_stdout() {
    // a terminal changes the line ends of binary output, for example `voices export - > voices.zip`
    assert!(read("mwpipe.sh").contains(r#"[ -t 0 ] && [ -t 1 ] || tty="-T""#));
}

#[test]
fn published_image_lets_docker_compose_decide_if_image_is_built_or_pulled() {
    let w = Wrapper::new().with_env_file();
    assert!(w.run(&["postprocess"], &[("MWPIPE_IMAGE", "ghcr.io/x/mwpipe:latest")]).status.success());
    assert_eq!(w.calls(), ["compose run --rm -T mwpipe postprocess"]);
}
