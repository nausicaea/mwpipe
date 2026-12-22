//! Tests for `docker/fetch-gitlab-tool.sh`, with a fake `curl`.

use std::fs;
use std::path::Path;
use std::process::Output;

use super::{WRITE_DATA, executable, root, sh, sha256_hex, stderr};

/// Run the fetch script with a fake curl. `arch` "" leaves TARGETARCH unset.
fn fetch(curl: Option<&str>, args: &[&str], arch: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let tmp = dir.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    if let Some(body) = curl {
        executable(&dir.path().join("curl"), &format!("#!/bin/sh\n{body}"));
    }
    let home = dir.path().display().to_string();
    let tmp_text = tmp.display().to_string();
    let mut env = vec![("HOME", home.as_str()), ("TMPDIR", tmp_text.as_str())];
    if !arch.is_empty() {
        env.push(("TARGETARCH", arch));
    }
    let output = sh(&root("docker/fetch-gitlab-tool.sh"), args, dir.path(), &env, None);
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "the script removes its temporary files");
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
