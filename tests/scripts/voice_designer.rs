//! The tests of `scripts/voice-designer.html` (ADR-0022).

use std::process::Command;

use regex::Regex;

use super::{read, root, stderr};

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
