//! Tests for `scripts/import-voicedesign-models.py`.

use std::fs;
use std::process::{Command, Stdio};

use rstest::rstest;

use super::{executable, python, root, stderr};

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
