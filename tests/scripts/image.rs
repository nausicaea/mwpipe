//! Tests for the `Dockerfile`: the pins and the user.

use regex::Regex;
use rstest::rstest;

use super::read;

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
