//! Tests for `compose.yaml` and its example override. The README promises the limits of the container, thus a change to them
//! must break a test.

use regex::Regex;
use rstest::rstest;

use super::{read, root};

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

pub(super) fn yaml(path: &str) -> yaml_rust2::Yaml {
    yaml_rust2::YamlLoader::load_from_str(&read(path)).unwrap().remove(0)
}

/// The `services.mwpipe` mapping of a compose file.
fn mwpipe_service(path: &str) -> yaml_rust2::Yaml {
    yaml(path)["services"]["mwpipe"].clone()
}

/// Docker Engine on Linux has no `host.docker.internal` without this entry.
#[test]
fn compose_gives_the_name_of_the_host() {
    let hosts = mwpipe_service("compose.yaml")["extra_hosts"].clone();
    assert_eq!(hosts[0].as_str(), Some("host.docker.internal:host-gateway"));
}

/// The TTS server is optional, its image is pinned, and it has the security settings of mwpipe.
#[rstest]
fn tts_service_is_optional_pinned_and_not_published(#[values("cuda", "vulkan", "cpu")] backend: &str) {
    let compose = yaml("compose.yaml");
    let name = format!("tts-{backend}");
    let service = &compose["services"][name.as_str()];
    assert_eq!(service["profiles"][0].as_str(), Some(name.as_str()), "it starts only on request");
    assert_eq!(service["command"][0].as_str(), Some(backend));
    let image = Regex::new(r"^ghcr\.io/0xshug0/audio\.cpp:[0-9.]+-full-(\w+)@sha256:[0-9a-f]{64}$").unwrap();
    let tag = image.captures(service["image"].as_str().unwrap()).unwrap()[1].to_string();
    assert!(tag.starts_with(backend), "{tag}");
    // the server has no key: only the network of compose can reach it
    assert!(service["ports"].is_badvalue());
    // the parser keeps `<<` as a key
    assert_eq!(service["<<"], compose["x-tts"]);
    let common = &compose["x-tts"];
    assert_eq!(common["read_only"].as_bool(), Some(true));
    assert_eq!(common["cap_drop"][0].as_str(), Some("ALL"));
    assert_eq!(common["security_opt"][0].as_str(), Some("no-new-privileges:true"));
}

/// The example settings agree with the TTS services: the host name, the port and the model.
#[test]
fn example_settings_use_the_tts_service() {
    let alias = yaml("compose.yaml")["x-tts"]["networks"]["default"]["aliases"][0].as_str().unwrap().to_string();
    let (settings, script) = (read("config/voices.toml"), read("docker/tts/start.sh"));
    assert!(settings.contains(&format!("\nendpoint = \"http://{alias}:8080/v1\"\n")));
    assert!(script.contains("--port \"${TTS_PORT:-8080}\""));
    // without --model-id, the name of the model is its family
    assert!(settings.contains("\nmodel = \"omnivoice\"\n") && script.contains("--family omnivoice"));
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

/// `cz bump` sets the image tag in compose.yaml (version_files in .cz.toml). Thus the tag is the version of mwpipe.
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
        assert!(root(name).is_file(), "{name}");
    }
}
