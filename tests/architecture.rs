//! Tests for the dependencies between the modules (ADR-0009).
//!
//! Each case gives a module and the modules that it must not use. The test reads the source files of the
//! module and finds each `crate::name` path.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use regex::Regex;
use rstest::rstest;

const SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src");

/// The source files of a module: `src/name.rs` and all files in `src/name/`, also in its subfolders (for
/// example `src/voices/cloning/http.rs`). `name` can be a path, for example `pipeline/openmw`.
fn sources(module: &str) -> Vec<PathBuf> {
    let file = Path::new(SRC).join(format!("{module}.rs"));
    let folder = Path::new(SRC).join(module);
    let mut files: Vec<PathBuf> = if file.is_file() { vec![file] } else { Vec::new() };
    if folder.is_dir() {
        files.extend(rust_files(&folder));
    }
    assert!(!files.is_empty(), "no module {module}");
    files.sort();
    files
}

/// The `.rs` files in a folder and in its subfolders.
fn rust_files(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
    files
}

/// The top-level modules that the source text uses with `crate::name` or `crate::{name, ...}`.
fn used_modules(text: &str) -> BTreeSet<String> {
    let path = Regex::new(r"crate::([a-z_][a-z0-9_]*)").unwrap();
    let mut used: BTreeSet<String> = path.captures_iter(text).map(|c| c[1].to_string()).collect();
    for (start, prefix) in text.match_indices("crate::{") {
        used.extend(group_items(&text[start + prefix.len()..]).iter().filter_map(|item| {
            let name = item.trim().split("::").next()?;
            (!name.is_empty()).then(|| name.to_string())
        }));
    }
    used
}

/// The items of a `{...}` group. `text` starts after its `{`. An item can contain a group.
fn group_items(text: &str) -> Vec<String> {
    let mut items = vec![String::new()];
    let mut depth = 0;
    for c in text.chars() {
        match c {
            '}' if depth == 0 => return items,
            ',' if depth == 0 => {
                items.push(String::new());
                continue;
            }
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        items.last_mut().expect("an item").push(c);
    }
    panic!("a group of `crate::{{` has no end");
}

#[rstest]
#[case::path("use crate::nexus::Nexus;", &["nexus"])]
#[case::group("use crate::{json::Id, util};", &["json", "util"])]
#[case::nested_group("use crate::{json::{Id, flag}, nexus::Nexus};", &["json", "nexus"])]
#[case::two_levels("use crate::{\n    util::{a::{B, C}, d},\n    tools,\n};", &["tools", "util"])]
#[case::inline("let x = crate::publish::V3Manifest::default();", &["publish"])]
fn finds_used_modules(#[case] text: &str, #[case] expected: &[&str]) {
    let expected: BTreeSet<String> = expected.iter().map(std::string::ToString::to_string).collect();
    assert_eq!(used_modules(text), expected);
}

/// The shared modules do not know the flows that use them. The openmw.cfg steps do not use the Nexus client or
/// the downloads cache.
#[rstest]
#[case::nexus("nexus", &["pipeline", "publish", "modlist", "install", "tools"])]
#[case::util(
    "util",
    &["archives", "collection", "downloads", "fomod", "install", "json", "modlist", "nexus", "openmw_cfg", "pipeline",
      "publish", "settings", "textures", "tools", "bsa", "tes3", "voices", "mlox"]
)]
#[case::downloads("downloads", &["pipeline", "publish", "modlist", "install", "nexus"])]
#[case::mlox("mlox", &["pipeline", "publish", "modlist", "install", "tools", "downloads"])]
#[case::bsa("bsa", &["pipeline", "publish", "modlist", "install", "nexus", "downloads", "tools", "textures", "voices"])]
#[case::tes3("tes3", &["pipeline", "publish", "modlist", "install", "nexus", "downloads", "tools", "textures", "voices"])]
#[case::openmw_steps("pipeline/openmw", &["nexus", "downloads", "archives", "install"])]
#[case::voices("voices", &["pipeline", "publish", "modlist", "install", "downloads", "archives"])]
#[case::voices_step("pipeline/voices", &["nexus", "downloads", "archives", "install"])]
fn module_does_not_use(#[case] module: &str, #[case] forbidden: &[&str]) {
    let mut errors = Vec::new();
    for file in sources(module) {
        let used = used_modules(&fs::read_to_string(&file).unwrap());
        for name in forbidden.iter().filter(|name| used.contains(**name)) {
            errors.push(format!("{} uses crate::{name}", file.display()));
        }
    }
    assert!(errors.is_empty(), "forbidden module dependencies (ADR-0009):\n{}", errors.join("\n"));
}

/// `publish` uses the install flow only through `pipeline::run_collection` and `pipeline::Workspace`.
#[rstest]
#[case::publish("publish", &["Pipeline", "ClientFactory"])]
fn module_does_not_name(#[case] module: &str, #[case] forbidden: &[&str]) {
    let mut errors = Vec::new();
    for file in sources(module) {
        let text = fs::read_to_string(&file).unwrap();
        for name in forbidden {
            if Regex::new(&format!(r"\b{name}\b")).unwrap().is_match(&text) {
                errors.push(format!("{} names {name}", file.display()));
            }
        }
    }
    assert!(errors.is_empty(), "forbidden names (ADR-0009):\n{}", errors.join("\n"));
}
