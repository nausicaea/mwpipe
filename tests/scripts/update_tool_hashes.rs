//! Tests for `docker/update-tool-hashes.sh`. The workflow `renovate-hashes` uses it on the branches of Renovate.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;

use super::{WRITE_DATA, executable, read, root, sh, sha256_hex, stderr};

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

/// Run git in `repo` with a fixed identity and a fixed commit date. Return its output.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repo)
        .env("GIT_COMMITTER_DATE", "2026-07-19T12:00:00Z")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", stderr(&output));
    String::from_utf8(output.stdout).unwrap().trim().to_string()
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
        git(&self.repo(), args);
    }

    fn run(&self) -> Output {
        self.run_with(&[])
    }

    fn run_with(&self, env: &[(&str, &str)]) -> Output {
        let home = self.dir.path().display().to_string();
        let env: Vec<(&str, &str)> = [("HOME", home.as_str())].into_iter().chain(env.iter().copied()).collect();
        sh(&root("docker/update-tool-hashes.sh"), &["HEAD"], &self.dir.path().join("bin"), &env, Some(&self.repo()))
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
    let git = |args: &[&str]| git(&rules, args);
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
