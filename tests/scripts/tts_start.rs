//! Tests for `docker/tts/start.sh`, with fake programs and without the network.

use std::fs;
use std::path::PathBuf;
use std::process::Output;

use regex::Regex;
use rstest::rstest;

use super::{executable, read, root, sh, stderr};

struct TtsStart {
    dir: tempfile::TempDir,
}

impl TtsStart {
    /// Fake programs: curl writes `download`, `sha256sum` gives the pinned hash for the text "good".
    fn new(download: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pin = Regex::new(r"(?m)^SHA256=([0-9a-f]{64})$").unwrap();
        let pin = pin.captures(&read("docker/tts/start.sh")).unwrap()[1].to_string();
        let log = dir.path().join("log");
        executable(
            &dir.path().join("bin/curl"),
            &format!(
                "#!/bin/sh\necho \"curl $*\" >> '{}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && printf {download} > \"$2\"; shift; done\n",
                log.display()
            ),
        );
        executable(
            &dir.path().join("bin/sha256sum"),
            &format!("#!/bin/sh\n[ \"$(cat \"$1\")\" = good ] && echo \"{pin}  $1\" || echo \"0  $1\"\n"),
        );
        executable(&dir.path().join("server"), &format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()));
        fs::create_dir_all(dir.path().join("models")).unwrap();
        fs::create_dir_all(dir.path().join("dri")).unwrap();
        TtsStart { dir }
    }

    fn model(&self) -> PathBuf {
        self.dir.path().join("models/omnivoice-bf16.gguf")
    }

    /// Run start.sh. The result has its output and the log of curl and the server.
    fn run(&self, backend: &str) -> (Output, String) {
        let path = |name: &str| self.dir.path().join(name).to_str().unwrap().to_string();
        let (models, devices, server) = (path("models"), path("dri"), path("server"));
        let env = [("TTS_MODELS_DIR", &*models), ("TTS_DEVICES_DIR", &*devices), ("TTS_SERVER", &*server)];
        let output = sh(&root("docker/tts/start.sh"), &[backend], &self.dir.path().join("bin"), &env, None);
        (output, fs::read_to_string(self.dir.path().join("log")).unwrap_or_default())
    }
}

#[rstest]
#[case::missing(None, true)]
#[case::different(Some("old"), true)]
#[case::present(Some("good"), false)]
fn tts_start_downloads_only_if_necessary(#[case] file: Option<&str>, #[case] download: bool) {
    let start = TtsStart::new("good");
    if let Some(text) = file {
        fs::write(start.model(), text).unwrap();
    }
    let (output, log) = start.run("cuda");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(log.contains("curl "), download, "{log}");
    assert_eq!(fs::read_to_string(start.model()).unwrap(), "good");
    assert!(log.contains("server --family omnivoice") && log.contains("--backend cuda"), "{log}");
}

/// A security control: the server does not start with a file that does not have the pinned SHA-256.
#[test]
fn tts_start_refuses_a_wrong_download() {
    let start = TtsStart::new("bad");
    let (output, log) = start.run("cpu");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("pinned SHA-256"), "{}", stderr(&output));
    assert!(!log.contains("server --family"), "{log}");
    assert_eq!(fs::read_dir(start.dir.path().join("models")).unwrap().count(), 0);
}

#[rstest]
#[case::usable(true)]
#[case::no_device(false)]
fn tts_start_with_vulkan_needs_a_usable_gpu(#[case] device: bool) {
    let start = TtsStart::new("good");
    if device {
        fs::write(start.dir.path().join("dri/renderD128"), "").unwrap();
    }
    let (output, log) = start.run("vulkan");
    assert_eq!(output.status.success(), device);
    assert_eq!(log.contains("--backend vulkan"), device, "{log}");
    assert_eq!(stderr(&output).contains("RENDER_GID"), !device);
}
