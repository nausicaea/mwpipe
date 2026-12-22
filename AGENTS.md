# Instructions for coding agents

This file gives the rules for AI coding agents that change mwpipe. Human contributors use
[CONTRIBUTING.md](CONTRIBUTING.md). The rules in CONTRIBUTING.md also apply to agents. This file does not
repeat them.

## The project

mwpipe is a Rust command-line program. It installs a Nexus Mods collection for OpenMW, and then runs the
post-processing tools (plox, delta_plugin, GOCoverify, Lumenaire). It runs in Docker: `mwpipe.sh` starts
`compose.yaml`, and the `Dockerfile` builds mwpipe and the tools. `build-collection` does the opposite
direction: it makes a Nexus collection from a mod list in `modlists/`.

## Read before you change the code

1. Read [CONTRIBUTING.md](CONTRIBUTING.md), especially the section "Rules".
2. Read the related section of [README.md](README.md) or, for the voices step, of
   [docs/voices-guide.md](docs/voices-guide.md). They are the user documentation.
3. Read [SECURITY.md](SECURITY.md) before you change the archive extraction, the Nexus client or the
   container settings.
4. Read the decision records in [docs/adr/](docs/adr/README.md) before you propose a large change.

## Structure

| Path | Contents |
| --- | --- |
| `src/main.rs` | The binary: it declares the modules. Arguments (clap): the doc comments are the `--help` text. |
| `src/pipeline/` | `Pipeline`, `Workspace` and the driver `run` (`mod.rs`), fetch, download and install (`steps.rs`), the openmw.cfg and tool steps (`openmw.rs`), plugin files (`plugins.rs`), the voices step (`voices.rs`, the generation with the TTS servers in `voices/generation.rs`, the reference clips in `voices/references.rs`, the commands for the files in `voices/commands.rs`, `voices preview` in `voices/preview.rs`). |
| `src/downloads.rs` | `DownloadCache`: the archives in the downloads directory, the MD5 cache and the removal of duplicates. |
| `src/nexus/` | The Nexus APIs (v1, v3, GraphQL) behind the trait `Nexus`; HTTP and downloads in `http.rs`. |
| `src/collection.rs`, `src/json.rs` | `collection.json`, `overrides.json` and the serde helpers for them. |
| `src/archives.rs`, `src/install.rs`, `src/fomod.rs` | Extraction, data folders and FOMOD installers. |
| `src/openmw_cfg.rs`, `src/tools.rs`, `src/textures.rs` | `openmw.cfg`, the external tools and the texture report. |
| `src/mlox.rs` | The pinned mlox rules for plox (ADR-0010): download and SHA-256 check. |
| `src/tes3.rs` | The reader for TES3 plugins (the header record, the records and the sub-records). |
| `src/bsa.rs` | The reader for TES3 BSA archives (the file names and the file contents). |
| `src/voices/` | The voices step: dialogue records (`records.rs`), the plan (`plan.rs`), the meaning of a target directory (`target.rs`), the jobs and their texts (`jobs.rs`, `text.rs`, the rules only for English in `english.rs`, the dictionary in `pronunciation.rs`), the files to make and their cache (`cache.rs`), the TTS client (`tts.rs`), the workers of a run (`generate.rs`), the output directory (`output.rs`), the rate and the time estimate (`estimate.rs`), the voice `original` (reference clips from the game, `cloning.rs` and `audio.rs`; the client for the cloning server in `cloning/http.rs`), the peak and the MP3 encoding with LAME (`audio.rs`, ADR-0019), `voices normalize` (`normalize.rs`), `voices preview` (`preview.rs`), and `voices export`/`voices import` (`transfer.rs`) (ADR-0011). |
| `src/modlist.rs`, `src/publish/` | `build-collection`: a mod list to a collection (`resolve.rs`, `manifest.rs`). |
| `src/util/`, `src/settings.rs` | Errors, logging, paths, files, JSON files, URLs (one file for each; `util/mod.rs` re-exports all items); the settings and their defaults. |
| `tests/architecture.rs` | The rules for the dependencies between the modules (ADR-0009). Add a rule when you add a boundary. |
| `src/testutil.rs` | Test helpers: `FakeClient` (no network), the fixture `dir`, `pipeline()`, `make_zip()`, `capture_reports()` (the reports in a buffer). |
| `tests.rs` in a module folder | The unit tests of that module. |
| `tests/scripts.rs` | Tests for `mwpipe.sh`, `docker/`, `scripts/`, `compose.yaml`, the `Dockerfile` and the workflows. |
| `docker/localai/` | The LocalAI image for a rented GPU: `localai-guard.sh` makes or checks the admin account before LocalAI accepts connections (ADR-0015); `models.yaml` and the `Dockerfile` pin the TTS model and its backend (ADR-0016). |
| `scripts/` | Python scripts (3.9 or later, standard library only) for the user on the host (`voices-cost.py`: the cost from the estimate of the voices step; `runpod-localai.py`: a LocalAI pod on RunPod and the key of mwpipe for it; `import-voicedesign-models.py` and `voice-designer.html`: the designed voices). |
| `data/` | Files that the binary contains (Lumenaire defaults, fallback keys, the pin of the mlox rules). |
| `modlists/`, `config/` | The mod lists of the maintainer and the example configuration. |

## Rules

- Do not change the command-line interface, the JSON files in the state and cache directories, or the
  Docker usage without a reason in the pull request. Users run mwpipe again on old state.
- Do not change `spec_hash` without a reason in the pull request. A change makes mwpipe install all mods again.
- Treat archives, `collection.json` and the Nexus answers as untrusted. Keep each path inside its folder
  (`util::safe_join`, `util::is_inside`) and keep the size limits.
- Send the API key only to `api.nexusmods.com`. Do not log the key. Do not add a flag that takes the key.
- Tests do not use the network. Use `FakeClient` or a fake `Http`.
- Write a test that checks one function with several inputs as an rstest table: `#[rstest]` with `#[case]`
  (or `#[values]`). Use the fixture `testutil::dir` for a temporary directory.
- Keep the dependencies few. Give a reason in the pull request for each new crate.
- Write the scripts in `scripts/` in Python 3.9 or later with the standard library only. macOS has Python 3.9
  with the Xcode Command Line Tools. `tests/scripts.rs` checks the syntax for Python 3.9.
- Write `--help` text and log messages in ASD-STE100, as the documentation.
- Update `README.md` (or `docs/voices-guide.md` for the voices step) when you change the behaviour that a
  user sees.

## Procedure: complete a change

1. Do the checks of CONTRIBUTING.md. Make sure that they pass without warnings.
2. Do not change the version number or `CHANGELOG.md`. The maintainer does this with `cz bump`.

## Old names

mwpipe was a Python program before the Rust rewrite (#40). Some helpers in `src/util/` still split lines
and URLs as Python does (`split_lines`, `UrlParts`). Do not add new Python formats to the
state files: use the formats of `serde` and `serde_json`.
