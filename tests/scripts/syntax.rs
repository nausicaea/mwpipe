//! Tests for the syntax of all scripts.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use rstest::rstest;

use super::{root, stderr};

#[rstest]
fn scripts_have_valid_syntax(
    #[values(
        "mwpipe.sh",
        "docker/fetch-gitlab-tool.sh",
        "docker/update-tool-hashes.sh",
        "docker/localai/localai-guard.sh",
        "docker/tts/start.sh",
        "docker/rust-sources.sh",
        "docker/alpine-sources.sh"
    )]
    script: &str,
) {
    let output = Command::new("sh").arg("-n").arg(root(script)).output().unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
}

/// macOS has Python 3.9 with the Xcode Command Line Tools: the scripts use no newer syntax.
#[rstest]
fn python_scripts_are_valid_for_python_3_9(
    #[values(
        "scripts/voices-cost.py",
        "scripts/runpod-localai.py",
        "scripts/runpod-audio-cpp.py",
        "docker/tts/gate.py",
        "scripts/import-voicedesign-models.py",
        "docker/third-party.py"
    )]
    script: &str,
) {
    let check = "import ast, sys; ast.parse(open(sys.argv[1]).read(), feature_version=(3, 9))";
    let output = Command::new("python3").args(["-B", "-c", check]).arg(root(script)).output().unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    // Only the bit of the owner: Git keeps one executable bit, and the umask can remove the bits of the others.
    let mode = fs::metadata(root(script)).unwrap().permissions().mode();
    assert_ne!(mode & 0o100, 0, "the script is not executable (mode {mode:o})");
}
