//! Tests for the scripts, the images, `compose.yaml` and the workflows: one module for each subject. This file has the
//! helpers that two or more modules use.

mod compose;
mod fake_http;
mod fetch_gitlab_tool;
mod image;
mod import_voicedesign_models;
mod licences;
mod localai_image;
mod mwpipe_sh;
mod runpod_audio_cpp;
mod runpod_localai;
mod syntax;
mod tts_gate;
mod tts_start;
mod update_tool_hashes;
mod voice_designer;
mod voices_cost;
mod workflows;

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sha2::{Digest, Sha256};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
/// Every download is "data". The first match of `case` can change that.
const WRITE_DATA: &str = "while [ $# -gt 0 ]; do [ \"$1\" = -o ] && printf data > \"$2\"; shift; done\n";
/// The admin password of LocalAI in the tests.
const PASSWORD: &str = "test-only-password-0123456789";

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
