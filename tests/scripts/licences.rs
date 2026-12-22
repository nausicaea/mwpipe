//! Tests for the licences and the source code in the images (ADR-0021).

use std::fs;
use std::process::{Command, Output};

use regex::Regex;

use super::{read, root, stderr};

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
