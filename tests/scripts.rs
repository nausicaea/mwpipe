//! Tests for the shell scripts and for the security settings in compose.yaml, the Dockerfile and the workflows.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use regex::Regex;
use rstest::rstest;
use sha2::{Digest, Sha256};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
/// `docker info` writes `$FAKE_INFO` (the runtime type); other commands are logged with the IDs.
const FAKE_DOCKER: &str = "#!/bin/sh\n[ \"$1\" = info ] && { printf \"%s\\n\" \"${FAKE_INFO:-}\"; exit 0; }\n\
    printf \"%s\\n\" \"$*\" >> \"$FAKE_LOG\"\nprintf \"PUID=%s PGID=%s\\n\" \"$PUID\" \"$PGID\" >> \"$FAKE_LOG\"\n";
/// Every download is "data". The first match of `case` can change that.
const WRITE_DATA: &str = "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && printf data > \"$2\"; shift; done\n";

fn root(path: &str) -> PathBuf {
    Path::new(ROOT).join(path)
}

fn read(path: &str) -> String {
    fs::read_to_string(root(path)).unwrap()
}

fn executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Run `sh script args` with only the given environment, and PATH with `bin` first.
fn sh(script: &Path, args: &[&str], bin: &Path, env: &[(&str, &str)], cwd: Option<&Path>) -> Output {
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let mut cmd = Command::new("sh");
    cmd.arg(script).args(args).env_clear().env("PATH", path).envs(env.iter().copied()).stdin(Stdio::null());
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.output().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn id(flag: &str) -> String {
    String::from_utf8(Command::new("id").arg(flag).output().unwrap().stdout).unwrap().trim().to_string()
}

// -- mwpipe.sh -------------------------------------------------------------------------------------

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
fn scripts_have_valid_syntax() {
    for script in [
        "mwpipe.sh",
        "docker/fetch-gitlab-tool.sh",
        "docker/update-tool-hashes.sh",
        "docker/localai/localai-guard.sh",
        "docker/rust-sources.sh",
        "docker/alpine-sources.sh",
    ] {
        let output = Command::new("sh").arg("-n").arg(root(script)).output().unwrap();
        assert!(output.status.success(), "{script}: {}", stderr(&output));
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
fn compose_passes_the_cloning_settings() {
    let compose = read("compose.yaml");
    assert!(compose.contains("VOICE_CLONING_CONSENT: ${VOICE_CLONING_CONSENT:-}"));
    assert!(compose.contains(r#"source: "${TTS_REFERENCE_DIR:-./references}", target: /references"#));
    assert!(
        compose.contains(
            r#"source: "${DESIGNED_VOICES_DIR:-./designed-voices}", target: /designed-voices, read_only: true"#
        )
    );
}

#[test]
fn compose_mounts_the_preview_folder() {
    let service = mwpipe_service("compose.yaml");
    let mount = service["volumes"]
        .as_vec()
        .unwrap()
        .iter()
        .find(|v| v["source"].as_str() == Some("${VOICE_PREVIEW_DIR:-./voice-preview}"))
        .unwrap();
    // mwpipe writes to the mount, and it gets the path of the mount in the container
    assert_eq!((mount["type"].as_str(), mount["read_only"].as_bool()), (Some("bind"), None));
    assert_eq!(mount["target"].as_str(), service["environment"]["VOICE_PREVIEW_DIR"].as_str());
    assert_eq!(mount["target"].as_str(), Some("/voice-preview"));
    assert!(read(".gitignore").lines().any(|line| line == "voice-preview/"));
}

/// Compose gives the container only the variables in `environment`. Without an entry, mwpipe ignores a value in `.env`.
#[rstest]
fn compose_passes_the_tool_settings(
    #[values("GOCOVERIFY_ARGS", "LUMENAIRE_ARGS", "RAYON_NUM_THREADS")] variable: &str,
) {
    let service = mwpipe_service("compose.yaml");
    assert_eq!(service["environment"][variable].as_str(), Some(format!("${{{variable}:-}}").as_str()));
}

#[test]
fn compose_mounts_both_secrets() {
    let compose = read("compose.yaml");
    assert!(compose.contains("secrets: [nexus_api_key, tts_api_key]"));
    assert!(compose.contains("${TTS_API_KEY_SECRET:-./secrets/tts_api_key}"));
}

/// The `services.mwpipe` mapping of a compose file.
fn mwpipe_service(path: &str) -> yaml_rust2::Yaml {
    let docs = yaml_rust2::YamlLoader::load_from_str(&read(path)).unwrap();
    docs[0]["services"]["mwpipe"].clone()
}

#[test]
fn compose_override_example_builds_its_own_image() {
    let example = mwpipe_service("compose.override.example.yaml");
    let release = mwpipe_service("compose.yaml");
    assert_eq!(example["pull_policy"].as_str(), Some("build"));
    let image = example["image"].as_str().unwrap();
    let release_image = release["image"].as_str().unwrap();
    assert!(release_image.starts_with("ghcr.io/nausicaea/mwpipe:"));
    assert!(!image.starts_with(release_image.split(':').next().unwrap()), "{image}");
}

#[test]
fn compose_override_is_ignored_by_git() {
    assert!(read(".gitignore").lines().any(|line| line == "compose.override.yaml"));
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

#[test]
fn rootless_docker_and_podman_use_container_root() {
    for info in [r#"["name=seccomp,profile=builtin","name=rootless","name=cgroupns"]"#, "true"] {
        let w = Wrapper::new().with_env_file();
        assert!(w.run(&["run"], &[("FAKE_INFO", info)]).status.success());
        assert!(w.log_text().contains("PUID=0 PGID=0"), "{info}");
    }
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

// -- docker/fetch-gitlab-tool.sh -------------------------------------------------------------------

/// The script downloads to a fixed file in /tmp, so these tests must not run at the same time.
static FETCH: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run the fetch script with a fake curl. `arch` "" leaves TARGETARCH unset.
fn fetch(curl: Option<&str>, args: &[&str], arch: &str) -> Output {
    let _lock = FETCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().unwrap();
    if let Some(body) = curl {
        executable(&dir.path().join("curl"), &format!("#!/bin/sh\n{body}"));
    }
    let home = dir.path().display().to_string();
    let mut env = vec![("HOME", home.as_str())];
    if !arch.is_empty() {
        env.push(("TARGETARCH", arch));
    }
    let output = sh(&root("docker/fetch-gitlab-tool.sh"), args, dir.path(), &env, None);
    let _ = fs::remove_file("/tmp/tool-linux-amd64.zip"); // the download of the script
    output
}

#[test]
fn build_without_buildkit_is_an_error() {
    let output = fetch(None, &["tool", "1.0"], "");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("TARGETARCH"));
}

#[test]
fn missing_ci_artifact_is_reported() {
    let output = fetch(Some("exit 22\n"), &["tool", "1.0"], "amd64");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("No CI artifact for tool 1.0"));
}

#[test]
fn checksum_mismatch_stops_the_install() {
    let output = fetch(Some(WRITE_DATA), &["tool", "1.0", &"0".repeat(64)], "amd64");
    assert!(!output.status.success());
    assert!(!Path::new("/out/tool").exists());
}

#[test]
fn print_sha256_writes_dockerfile_args() {
    let curl = format!("case \"$*\" in *sha256sum*) exit 22;; esac\n{WRITE_DATA}");
    let output = fetch(Some(&curl), &["--print-sha256", "tool", "1.0"], "");
    assert!(output.status.success(), "{}", stderr(&output));
    let digest = sha256_hex(b"data");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [format!("ARG TOOL_SHA256_AMD64={digest}"), format!("ARG TOOL_SHA256_ARM64={digest}")]
    );
}

#[test]
fn print_sha256_stops_if_the_published_checksum_differs() {
    let curl = format!("case \"$*\" in *sha256sum*) echo \"{}  x\"; exit 0;; esac\n{WRITE_DATA}", "0".repeat(64));
    let output = fetch(Some(&curl), &["--print-sha256", "tool", "1.0"], "");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("not the same"));
}

// -- docker/update-tool-hashes.sh (the renovate-hashes workflow uses it on Renovate branches) ------

fn tool_dockerfile(gocoverify: &str) -> String {
    tool_dockerfile_with(gocoverify, "26.06")
}

fn tool_dockerfile_with(gocoverify: &str, sevenzip: &str) -> String {
    let zero = "0".repeat(64);
    format!(
        "ARG GOCOVERIFY_VERSION={gocoverify}\nARG GOCOVERIFY_SHA256_AMD64={zero}\nARG GOCOVERIFY_SHA256_ARM64={zero}\n\
         ARG LUMENAIRE_VERSION=1.0\nARG LUMENAIRE_SHA256_AMD64={zero}\nARG LUMENAIRE_SHA256_ARM64={zero}\n\
         ARG SEVENZIP_VERSION={sevenzip}\nARG SEVENZIP_SHA256_SRC={zero}\nARG SEVENZIP_SHA256_AMD64={zero}\nARG SEVENZIP_SHA256_ARM64={zero}\n"
    )
}

/// A git repository with the base Dockerfile committed, and a fake curl (every zip is "data", no checksum files).
struct HashRepo {
    dir: tempfile::TempDir,
}

impl HashRepo {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        executable(
            &dir.path().join("bin/curl"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/../curl.log\"\n\
                 case \"$*\" in *sha256sum*) exit 22;; esac\n{WRITE_DATA}"
            ),
        );
        let repo = HashRepo { dir };
        fs::create_dir(repo.repo()).unwrap();
        repo.git(&["init", "-q"]);
        fs::write(repo.dockerfile(), tool_dockerfile("1.0")).unwrap();
        repo.git(&["add", "Dockerfile"]);
        repo.git(&["commit", "-qm", "base"]);
        repo
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn dockerfile(&self) -> PathBuf {
        self.repo().join("Dockerfile")
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(self.repo())
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn run(&self) -> Output {
        let home = self.dir.path().display().to_string();
        sh(
            &root("docker/update-tool-hashes.sh"),
            &["HEAD"],
            &self.dir.path().join("bin"),
            &[("HOME", &home)],
            Some(&self.repo()),
        )
    }
}

#[test]
fn only_the_tool_with_a_new_version_gets_new_values() {
    let r = HashRepo::new();
    fs::write(r.dockerfile(), tool_dockerfile("1.1")).unwrap();
    let output = r.run();
    assert!(output.status.success(), "{}", stderr(&output));
    let digest = sha256_hex(b"data");
    let text = fs::read_to_string(r.dockerfile()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&format!("ARG GOCOVERIFY_SHA256_AMD64={digest}").as_str()));
    assert!(lines.contains(&format!("ARG GOCOVERIFY_SHA256_ARM64={digest}").as_str()));
    assert!(lines.contains(&format!("ARG LUMENAIRE_SHA256_AMD64={}", "0".repeat(64)).as_str())); // the version did not change
}

#[test]
fn a_new_7zip_version_gets_new_values_from_the_release_files() {
    let r = HashRepo::new();
    fs::write(r.dockerfile(), tool_dockerfile_with("1.0", "26.07")).unwrap();
    let output = r.run();
    assert!(output.status.success(), "{}", stderr(&output));
    let digest = sha256_hex(b"data");
    let text = fs::read_to_string(r.dockerfile()).unwrap();
    assert!(text.contains(&format!("ARG SEVENZIP_SHA256_AMD64={digest}\n")));
    assert!(text.contains(&format!("ARG SEVENZIP_SHA256_ARM64={digest}\n")));
    assert!(text.contains(&format!("ARG SEVENZIP_SHA256_SRC={digest}\n")));
    assert!(text.contains(&format!("ARG GOCOVERIFY_SHA256_AMD64={}\n", "0".repeat(64))));
    let urls = fs::read_to_string(r.dir.path().join("curl.log")).unwrap();
    assert!(urls.contains("https://github.com/ip7z/7zip/releases/download/26.07/7z2607-linux-x64.tar.xz"), "{urls}");
    assert!(urls.contains("https://github.com/ip7z/7zip/releases/download/26.07/7z2607-linux-arm64.tar.xz"));
    assert!(urls.contains("https://github.com/ip7z/7zip/releases/download/26.07/7z2607-src.tar.xz"));
}

/// A git repository with mlox rules files, and the pin file of this commit (date and hashes set to 0).
fn mlox_rules(r: &HashRepo) -> (String, String) {
    let rules = r.dir.path().join("mlox-rules");
    fs::create_dir(&rules).unwrap();
    fs::write(rules.join("mlox_base.txt"), "[Order]\na.esp\nb.esp\n").unwrap();
    fs::write(rules.join("mlox_user.txt"), "[Order]\nc.esp\n").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(&rules)
            .env("GIT_COMMITTER_DATE", "2026-07-19T12:00:00Z")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "rules"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let zero = "0".repeat(64);
    let pin = format!(
        "# renovate: datasource=git-refs depName=mlox-rules packageName=x branch=main\n\
         MLOX_RULES_COMMIT={commit}\nMLOX_RULES_DATE=0\nMLOX_BASE_SHA256={zero}\nMLOX_USER_SHA256={zero}\n"
    );
    fs::create_dir_all(r.repo().join("data")).unwrap();
    fs::write(r.repo().join("data/mlox-rules.txt"), &pin).unwrap();
    (format!("file://{}", rules.display()), pin)
}

impl HashRepo {
    fn run_with(&self, env: &[(&str, &str)]) -> Output {
        let home = self.dir.path().display().to_string();
        let env: Vec<(&str, &str)> = [("HOME", home.as_str())].into_iter().chain(env.iter().copied()).collect();
        sh(&root("docker/update-tool-hashes.sh"), &["HEAD"], &self.dir.path().join("bin"), &env, Some(&self.repo()))
    }
}

#[test]
fn a_new_mlox_commit_gets_its_date_and_hashes() {
    let r = HashRepo::new();
    let (url, _) = mlox_rules(&r);
    let output = r.run_with(&[("MLOX_RULES_GIT", &url)]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = fs::read_to_string(r.repo().join("data/mlox-rules.txt")).unwrap();
    assert!(text.contains("\nMLOX_RULES_DATE=2026-07-19\n"), "{text}");
    assert!(text.contains(&format!("\nMLOX_BASE_SHA256={}\n", sha256_hex(b"[Order]\na.esp\nb.esp\n"))));
    assert!(text.contains(&format!("\nMLOX_USER_SHA256={}\n", sha256_hex(b"[Order]\nc.esp\n"))));
    assert_eq!(fs::read_to_string(r.dockerfile()).unwrap(), tool_dockerfile("1.0")); // no tool changed
}

#[test]
fn an_unchanged_mlox_commit_keeps_its_values() {
    let r = HashRepo::new();
    let (_, pin) = mlox_rules(&r);
    r.git(&["add", "data/mlox-rules.txt"]);
    r.git(&["commit", "-qm", "pin"]);
    let output = r.run_with(&[("MLOX_RULES_GIT", "file:///nonexistent")]); // no fetch is necessary
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fs::read_to_string(r.repo().join("data/mlox-rules.txt")).unwrap(), pin);
}

/// A model file with a Hugging Face pin. `commit` is a letter: the commit is 40 times that letter.
fn models_yaml(commit: char, sha: char) -> String {
    let (commit, sha) = (commit.to_string().repeat(40), sha.to_string().repeat(64));
    format!(
        "- name: m\n  # renovate: datasource=git-refs depName=m packageName=https://huggingface.co/o/r branch=main\n  \
         # M_COMMIT={commit}\n  files:\n    - filename: m/a.gguf\n      sha256: {sha}\n      \
         uri: huggingface://o/r/a.gguf@{commit}\n    - filename: m/b.gguf\n      sha256: {sha}\n      \
         uri: huggingface://o/r/sub/b.gguf@{commit}\n"
    )
}

#[rstest]
#[case::new_commit('b', true)]
#[case::same_commit('a', false)]
fn a_new_model_commit_gets_its_hashes_from_hugging_face(#[case] commit: char, #[case] changed: bool) {
    let r = HashRepo::new();
    let file = r.repo().join("docker/localai/models.yaml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, models_yaml('a', '0')).unwrap();
    r.git(&["add", "docker"]);
    r.git(&["commit", "-qm", "models"]);
    fs::write(&file, models_yaml(commit, '0')).unwrap();
    // the API answer: the files of the repository at the commit, with their SHA-256 (LFS files only)
    let answer = r#"{"siblings":[{"rfilename":"a.gguf","lfs":{"sha256":"AAA"}},{"rfilename":"sub/b.gguf","lfs":{"sha256":"BBB"}},{"rfilename":"README.md"}]}"#;
    fs::write(r.dir.path().join("answer.json"), answer.replace("AAA", &"1".repeat(64)).replace("BBB", &"2".repeat(64)))
        .unwrap();
    executable(
        &r.dir.path().join("bin/curl"),
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$(dirname \"$0\")/../curl.log\"\n\
         while [ $# -gt 0 ]; do [ \"$1\" = -o ] && cp \"$(dirname \"$0\")/../answer.json\" \"$2\"; shift; done\n",
    );
    let output = r.run();
    assert!(output.status.success(), "{}", stderr(&output));
    let text = fs::read_to_string(&file).unwrap();
    let curl = fs::read_to_string(r.dir.path().join("curl.log")).unwrap_or_default();
    if changed {
        let b = "b".repeat(40);
        assert!(
            text.contains(&format!("sha256: {}\n      uri: huggingface://o/r/a.gguf@{b}\n", "1".repeat(64))),
            "{text}"
        );
        assert!(
            text.contains(&format!("sha256: {}\n      uri: huggingface://o/r/sub/b.gguf@{b}\n", "2".repeat(64))),
            "{text}"
        );
        assert!(curl.contains(&format!("https://huggingface.co/api/models/o/r/revision/{b}?blobs=true")), "{curl}");
    } else {
        assert_eq!(text, models_yaml('a', '0'));
        assert_eq!(curl, "");
    }
}

#[test]
fn a_model_file_that_is_not_at_the_new_commit_stops_the_update() {
    let r = HashRepo::new();
    let file = r.repo().join("docker/localai/models.yaml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, models_yaml('b', '0')).unwrap();
    fs::write(r.dir.path().join("answer.json"), r#"{"siblings":[{"rfilename":"a.gguf","lfs":{"sha256":"x"}}]}"#)
        .unwrap();
    executable(
        &r.dir.path().join("bin/curl"),
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && cp \"$(dirname \"$0\")/../answer.json\" \"$2\"; shift; done\n",
    );
    let output = r.run();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("No file sub/b.gguf in o/r"), "{}", stderr(&output));
    assert_eq!(fs::read_to_string(&file).unwrap(), models_yaml('b', '0'));
}

#[test]
fn the_mlox_pin_file_is_a_git_refs_pin_for_renovate() {
    let text = read("data/mlox-rules.txt");
    assert!(text.contains("# renovate: datasource=git-refs depName=mlox-rules packageName=https://github.com/DanaePlays/mlox-rules branch=main\nMLOX_RULES_COMMIT="));
    let workflow = read(".github/workflows/renovate-hashes.yml");
    assert!(workflow.contains("data/mlox-rules.txt"), "the workflow must run when the pin changes");
}

#[test]
fn no_version_change_changes_nothing() {
    let r = HashRepo::new();
    let output = r.run();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fs::read_to_string(r.dockerfile()).unwrap(), tool_dockerfile("1.0"));
}

#[test]
fn a_missing_sha256_arg_is_an_error() {
    let r = HashRepo::new();
    fs::write(r.dockerfile(), tool_dockerfile("1.1").replace("GOCOVERIFY_SHA256_ARM64", "X")).unwrap();
    let output = r.run();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("has no ARG GOCOVERIFY_SHA256_ARM64"));
}

// -- scripts/*.py ----------------------------------------------------------------------------------

/// Run a Python script of `scripts/` without a bytecode cache, with only these environment variables.
fn python(script: &str, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new("python3")
        .arg("-B")
        .arg(root(script))
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn python_scripts_are_valid_for_python_3_9() {
    // macOS has Python 3.9 with the Xcode Command Line Tools: the scripts use no newer syntax.
    for script in [
        "scripts/voices-cost.py",
        "scripts/runpod-localai.py",
        "scripts/import-voicedesign-models.py",
        "docker/third-party.py",
    ] {
        let check = "import ast, sys; ast.parse(open(sys.argv[1]).read(), feature_version=(3, 9))";
        let output = Command::new("python3").args(["-B", "-c", check]).arg(root(script)).output().unwrap();
        assert!(output.status.success(), "{script}: {}", stderr(&output));
        // Only the bit of the owner: Git keeps one executable bit, and the umask can remove the bits of the others.
        let mode = fs::metadata(root(script)).unwrap().permissions().mode();
        assert_ne!(mode & 0o100, 0, "{script} is not executable (mode {mode:o})");
    }
}

// -- scripts/voices-cost.py ------------------------------------------------------------------------

const ESTIMATE_JSON: &str = r#"{"voices": {"counts": {}, "estimate": {
    "rate": {"model": "m", "servers": ["pod"], "texts": 10, "seconds_per_text": 3.0, "seconds_per_character": 0.02},
    "hours": 12.5, "texts": 3, "characters": 6,
    "sources": [{"source": "Tamriel Rebuilt.esp", "hours": 10.0, "texts": 2, "characters": 4}]}}}"#;

const ESTIMATE_TABLE: &str = "rate: 3.00 s for each text + 2.0 s for each 100 characters (10 texts measured with pod)
source               hours  texts  characters  cost
Tamriel Rebuilt.esp   10.0      2           4  2.20
(all sources)         12.5      3           6  2.75
";

#[rstest]
#[case::price(&["0.22"], ESTIMATE_JSON, 0, ESTIMATE_TABLE)]
#[case::no_estimate(&["0.22"], r#"{"voices": {"counts": {}}}"#, 1, "")]
#[case::no_voices(&["0.22"], "{}", 1, "")]
#[case::not_json(&["0.22"], "I voices: estimate: 1.0 hours", 1, "")]
#[case::not_complete(&["0.22"], r#"{"voices": {"estimate": {"rate": {}}}}"#, 1, "")]
#[case::not_a_number(&["0.2x"], ESTIMATE_JSON, 2, "")]
#[case::no_price(&[], ESTIMATE_JSON, 2, "")]
fn voices_cost_multiplies_the_hours(
    #[case] args: &[&str],
    #[case] json: &str,
    #[case] code: i32,
    #[case] expected: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("voices.json");
    fs::write(&file, json).unwrap();
    let mut args = args.to_vec();
    if !args.is_empty() {
        args.push(file.to_str().unwrap());
    }
    let output = python("scripts/voices-cost.py", &args, &[]);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[test]
fn voices_cost_reads_stdin() {
    let mut child = Command::new("python3")
        .args(["-B", root("scripts/voices-cost.py").to_str().unwrap(), "0.24"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write as _;
    child.stdin.take().unwrap().write_all(ESTIMATE_JSON.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("(all sources)         12.5      3           6  3.00\n"));
}

// -- scripts/runpod-localai.py ---------------------------------------------------------------------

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
    let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let (output, requests, _dir) = runpod_localai(&["--template", "t", "--stop-after", "1.5", "G"], &[], &[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stop = request_body(&requests, "POST /runpod/v2/pods")["stopAt"].as_str().unwrap().to_string();
    let stop = chrono_free_seconds(&stop);
    assert!((before + 5400 - 5..=before + 5400 + 60).contains(&stop), "{stop} {before}");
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

// -- scripts/import-voicedesign-models.py ----------------------------------------------------------

#[rstest]
#[case::defaults(&[], 0, &["audio-cpp-qwen3-tts-voicedesign.yaml"])]
#[case::other_models(&["maya1", "moss", "firered"], 0, &["audio-cpp-maya1.yaml", "audio-cpp-moss-voicegen.yaml", "audio-cpp-fireredtts3-instruct.yaml"])]
#[case::unknown_model(&["nothing"], 2, &[])]
#[case::unknown_option(&["--nothing"], 2, &[])]
fn import_voicedesign_models_dry_run(#[case] args: &[&str], #[case] code: i32, #[case] yamls: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().to_str().unwrap();
    let mut all = vec!["--dry-run", "--backend", "audio-cpp", "--models-dir", models];
    all.extend(args);
    let output = python("scripts/import-voicedesign-models.py", &all, &[]);
    assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let written: Vec<&str> = stdout.lines().filter_map(|l| l.strip_prefix("[dry-run] write ")).collect();
    let expected: Vec<String> = yamls.iter().map(|y| format!("{models}/{y}")).collect();
    assert_eq!(written, expected);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0, "a dry run writes no files");
}

#[test]
fn import_voicedesign_models_writes_the_config_of_a_model() {
    let dir = tempfile::tempdir().unwrap();
    let models = dir.path().to_str().unwrap();
    let file = dir.path().join("audio-cpp/Maya1-GGUF/maya1-q8_0.gguf");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, b"model").unwrap();
    // hf is a fake that does nothing: the script then writes only the YAML file
    let bin = dir.path().join("bin");
    executable(&bin.join("hf"), "#!/bin/sh\nexit 0\n");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let output = Command::new("python3")
        .args(["-B", root("scripts/import-voicedesign-models.py").to_str().unwrap()])
        .args(["--backend", "audio-cpp", "--models-dir", models, "maya1"])
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    let yaml = fs::read_to_string(dir.path().join("audio-cpp-maya1.yaml")).unwrap();
    let expected = "backend: audio-cpp\nknown_usecases:\n    - tts\nname: audio-cpp-maya1\noptions:\n    - backend:best\nparameters:\n    model: audio-cpp/Maya1-GGUF/maya1-q8_0.gguf\n";
    assert_eq!(yaml, expected);
}

// -- docker/localai/localai-guard.sh ---------------------------------------------------------------

const PASSWORD: &str = "test-only-password-0123456789";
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

// -- workflows -------------------------------------------------------------------------------------

#[test]
fn a_run_on_a_renovate_branch_does_not_publish() {
    let docker = read(".github/workflows/docker.yml");
    let publish = "github.event_name == 'push' || (github.event_name == 'workflow_dispatch' \
                   && github.ref_name == github.event.repository.default_branch)";
    assert_eq!(docker.matches(publish).count(), 2); // env.PUBLISH and the merge job
    assert!(!docker.contains("github.event_name != 'pull_request'"));
}

#[test]
fn localai_image_is_published_only_from_the_default_branch() {
    let workflow = read(".github/workflows/localai-image.yml");
    assert!(!workflow.contains("pull_request"));
    assert!(workflow.contains("if: github.ref_name == github.event.repository.default_branch"));
    let (check, push) = (workflow.find("Stop if the package is public"), workflow.find("push: true"));
    assert!(check.is_some() && check < push, "the image is private (ADR-0021)");
    assert!(workflow.contains("permissions: {}"));
}

#[test]
fn renovate_ignores_the_commits_of_the_hash_workflow() {
    let workflow = read(".github/workflows/renovate-hashes.yml");
    let email = "41898282+github-actions[bot]@users.noreply.github.com";
    assert!(workflow.contains(email));
    assert!(read("renovate.json5").contains(email));
    assert!(workflow.contains("startsWith(github.head_ref, 'renovate/')"));
    assert!(workflow.contains("gh workflow run docker.yml"));
}

// -- licences (ADR-0021) ---------------------------------------------------------------------------

/// A stage that gives a program or a package to the program image must also give its licence, and its source code to
/// the source image.
#[test]
fn each_program_of_the_image_has_its_licence_and_its_source_code() {
    let dockerfile = read("Dockerfile");
    let (before, runtime) = dockerfile.split_once("\nFROM runtime-base\n").unwrap();
    let sources = &before[before.find("FROM scratch AS sources").unwrap()..];
    let from = Regex::new(r"COPY --from=([\w-]+)[^\n]* /usr/local/bin/").unwrap();
    let programs: Vec<&str> = from.captures_iter(runtime).map(|c| c.get(1).unwrap().as_str()).collect();
    assert_eq!(programs, ["rust-tools", "go-tools", "tes3cmd", "seven-zip", "mwpipe"]);
    let licences = Regex::new(r"COPY --from=([\w-]+) \S+ /usr/share/licenses/").unwrap();
    let licences: Vec<&str> = licences.captures_iter(runtime).map(|c| c.get(1).unwrap().as_str()).collect();
    // tes3cmd is one script under the MIT licence, thus its source code is in the program image
    for stage in ["mwpipe-sources", "rust-tool-sources", "go-tools", "seven-zip", "alpine-sources"] {
        assert!(licences.contains(&stage), "{stage}");
        assert!(sources.contains(&format!("COPY --from={stage} /sources /")), "{stage}");
    }
    assert!(licences.contains(&"tes3cmd"));
    assert!(runtime.contains("COPY THIRD-PARTY.md /usr/share/licenses/"));
    assert!(!runtime.contains("apk add"), "alpine-sources reads the packages of runtime-base");
}

#[test]
fn the_source_image_is_published_with_the_program_image() {
    let docker = read(".github/workflows/docker.yml");
    assert!(docker.contains("target: sources"));
    let (sources, program) = (docker.find("- image: sources"), docker.find("- image: program"));
    assert!(sources.is_some() && sources < program, "the source image gets its tag first");
    assert!(docker.contains("max-parallel: 1"));
    assert!(docker.contains("cargo deny --locked check licenses"));
}

/// A crate in the input of docker/third-party.py.
#[derive(Default)]
struct Crate {
    name: &'static str,
    licence: Option<&'static str>,
    /// `None` for a normal dependency, or "build".
    kind: Option<&'static str>,
    /// The text of the licence file.
    text: Option<&'static str>,
}

/// Run docker/third-party.py for a program `app` that depends on `crates`.
fn third_party(crates: &[Crate]) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let package = |name: &str, licence: Option<&str>| {
        serde_json::json!({
            "id": name, "name": name, "version": "1.0.0", "license": licence, "license_file": null, "authors": ["A"],
            "source": "registry+x", "manifest_path": dir.path().join(name).join("Cargo.toml"),
            "targets": [{"kind": ["lib"]}],
        })
    };
    let mut all = vec![package("app", Some("Unlicense"))];
    let mut nodes = Vec::new();
    let mut deps = Vec::new();
    for Crate { name, licence, kind, text } in crates {
        all.push(package(name, *licence));
        nodes.push(serde_json::json!({"id": name, "deps": []}));
        deps.push(serde_json::json!({"pkg": name, "dep_kinds": [{"kind": kind}]}));
        fs::create_dir_all(dir.path().join(name)).unwrap();
        if let Some(text) = text {
            fs::write(dir.path().join(name).join("LICENSE-MIT"), text).unwrap();
        }
    }
    nodes.push(serde_json::json!({"id": "app", "deps": deps}));
    let metadata = serde_json::json!({"packages": all, "workspace_members": ["app"], "resolve": {"nodes": nodes}});
    let input = dir.path().join("metadata.json");
    fs::write(&input, metadata.to_string()).unwrap();
    let mut python = Command::new("python3");
    python.arg(root("docker/third-party.py")).arg("app").stdin(fs::File::open(input).unwrap());
    python.output().unwrap()
}

#[test]
fn third_party_lists_the_linked_crates_and_each_text_one_time() {
    let output = third_party(&[
        Crate { name: "one", licence: Some("MIT"), text: Some("The text"), ..Default::default() },
        Crate { name: "two", licence: Some("MIT"), text: Some("The text"), ..Default::default() },
        Crate { name: "three", licence: Some("ISC"), ..Default::default() },
        Crate { name: "builder", licence: Some("GPL-3.0"), kind: Some("build"), text: Some("Other text") },
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("- one 1.0.0: MIT\n"), "{text}");
    assert!(text.contains("source: https://crates.io/crates/one/1.0.0"));
    assert_eq!(text.matches("The text").count(), 1);
    assert!(text.contains("one 1.0.0, two 1.0.0\n"));
    assert!(text.contains("/usr/share/licenses/common: three 1.0.0\n"));
    assert!(!text.contains("builder"), "a build dependency is not in the binary");
}

#[test]
fn third_party_stops_if_a_crate_has_no_licence() {
    let output = third_party(&[Crate { name: "unknown", ..Default::default() }]);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unknown 1.0.0 gives no licence"));
}

// -- container hardening (the README promises these limits, so a change to them must break a test) --

/// `cz bump` sets the image tag in compose.yaml (version_files in .cz.toml). Thus the tag is the version of mwpipe.
/// The page has no build step: tests/voice-designer.test.js runs its script in Node.js, in a container without a
/// network (ADR-0022). Only the first run uses the network, to pull the image.
#[test]
fn voice_designer_page() {
    let dockerfile = read("docker/node/Dockerfile");
    let image = dockerfile.lines().find_map(|line| line.strip_prefix("FROM ")).unwrap();
    let mut docker = Command::new("docker");
    // label=disable: with SELinux, a container cannot read the files of the repository without it
    docker.args(["run", "--rm", "--network=none", "--read-only", "--security-opt=label=disable"]);
    for dir in ["scripts", "tests"] {
        docker.arg(format!("--mount=type=bind,source={},target=/mwpipe/{dir},readonly", root(dir).display()));
    }
    docker.args([image, "node", "--test", "--test-reporter=tap", "/mwpipe/tests/voice-designer.test.js"]);
    let output = docker.output().expect("this test needs the command docker (see CONTRIBUTING.md)");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "the test in the container {image} failed:\n{text}{}", stderr(&output));
    assert!(Regex::new(r"(?m)^# pass [1-9]").unwrap().is_match(&text), "the container did no tests:\n{text}");
}

#[test]
fn compose_uses_the_image_of_the_current_version() {
    let cargo = read("Cargo.toml");
    let version = Regex::new(r#"(?m)^version = "([^"]+)"$"#).unwrap().captures(&cargo).unwrap()[1].to_string();
    assert!(read("compose.yaml").contains(&format!("    image: ghcr.io/nausicaea/mwpipe:{version}\n")));
    assert!(read(".cz.toml").contains(r#"version_files = ["compose.yaml:image: ghcr\\.io/nausicaea/mwpipe:"]"#));
}

#[test]
fn compose_limits() {
    let compose = read("compose.yaml");
    for setting in ["read_only: true", "cap_drop: [ALL]", r#"security_opt: ["no-new-privileges:true"]"#] {
        assert!(compose.contains(setting), "{setting}");
    }
}

#[test]
fn compose_config_files_are_mounted_read_only_by_the_compose_configs_feature() {
    let compose = read("compose.yaml");
    assert!(compose.contains("MWPIPE_OVERRIDES: /config/overrides.json"));
    assert!(!compose.contains("privileged"));
}

#[test]
fn compose_config_files_are_in_the_repository() {
    let file = Regex::new(r"file: \./(config/[^\s]+)").unwrap();
    let compose = read("compose.yaml");
    let files: Vec<&str> = file.captures_iter(&compose).map(|c| c.get(1).unwrap().as_str()).collect();
    assert!(files.contains(&"config/voices.toml"), "{files:?}");
    for name in files {
        assert!(Path::new(env!("CARGO_MANIFEST_DIR")).join(name).is_file(), "{name}");
    }
}

#[test]
fn image_runs_as_a_normal_user() {
    let dockerfile = read("Dockerfile");
    let users: Vec<&str> = dockerfile.lines().filter(|l| l.starts_with("USER ")).collect();
    assert_eq!(users, ["USER modder"]);
    assert!(dockerfile.lines().any(|l| l.starts_with("RUN adduser -D -u 1000 modder")));
}

#[rstest]
#[case::program("Dockerfile")]
#[case::node("docker/node/Dockerfile")]
fn base_images_are_pinned_by_digest(#[case] path: &str) {
    let digest = Regex::new(r"@sha256:[0-9a-f]{64}").unwrap();
    let dockerfile = read(path);
    let mut stages = vec!["scratch"]; // a FROM line can also name an earlier stage
    for line in dockerfile.lines().filter(|l| l.starts_with("FROM ")) {
        let words: Vec<&str> = line.split_whitespace().collect();
        assert!(digest.is_match(words[1]) || stages.contains(&words[1]), "{line}");
        stages.extend(words.get(3));
    }
}

#[test]
fn tools_are_pinned_by_commit_and_sha256() {
    let dockerfile = read("Dockerfile");
    assert!(!dockerfile.contains("--tag")); // a tag can move; cargo install uses --rev
    for tool in ["DELTA_PLUGIN", "PLOX"] {
        assert!(Regex::new(&format!(r"ARG {tool}_COMMIT=[0-9a-f]{{40}}\n")).unwrap().is_match(&dockerfile), "{tool}");
        assert!(dockerfile.contains(&format!("--rev \"${tool}_COMMIT\"")), "{tool}");
    }
    for tool in ["GOCOVERIFY", "LUMENAIRE", "SEVENZIP"] {
        for arch in ["AMD64", "ARM64"] {
            let arg = Regex::new(&format!(r"ARG {tool}_SHA256_{arch}=[0-9a-f]{{64}}\n")).unwrap();
            assert!(arg.is_match(&dockerfile), "{tool} {arch}");
        }
    }
}

#[test]
fn mwpipe_is_built_from_the_locked_sources() {
    let dockerfile = read("Dockerfile");
    assert!(dockerfile.contains("cargo build --release --locked"));
    assert!(dockerfile.contains(r#"ENTRYPOINT ["mwpipe"]"#));
}

#[test]
fn ci_and_docker_use_the_pinned_toolchain() {
    // Renovate updates the exact version in rust-toolchain.toml. A channel name such as "stable" would not be pinned.
    let channel = Regex::new(r#"(?m)^channel = "[0-9]+\.[0-9]+\.[0-9]+"$"#).unwrap();
    assert!(channel.is_match(&read("rust-toolchain.toml")));
    assert!(read("Dockerfile").contains("COPY rust-toolchain.toml"));
    let workflow = read(".github/workflows/docker.yml");
    assert!(workflow.contains("rustup toolchain install\n"));
    assert!(!workflow.contains("stable"));
    assert!(workflow.contains("cargo audit --deny warnings"));
}
