# Architecture

This document is for developers. It shows how the code is organized and where to start. To prepare the development
environment and to do the checks, read [CONTRIBUTING.md](../CONTRIBUTING.md).

## Overview

mwpipe is one Rust binary. It has three flows, and each command starts one of them:

| Flow | Command | Start to read at |
| --- | --- | --- |
| Install a collection | `run`, `postprocess` | `Pipeline::run` in `src/pipeline/mod.rs` |
| Make a collection | `build-collection` | `build_collection` in `src/publish/mod.rs` |
| Make voice files | `voices` | `src/pipeline/voices.rs`, then `src/voices/mod.rs` |

The install flow is a list of steps (`Step::ALL`). Each step is idempotent and keeps its results in files. mwpipe has no
database and no server.

- `Pipeline` has the Nexus client and the downloads cache. It does the steps that get and install the mods.
- `Workspace` is the part without network access. It does the steps that change `openmw.cfg` and run the tools.
- mwpipe runs the external tools (plox, delta_plugin, GOCoverify, Lumenaire, tes3cmd) as subprocesses
  ([ADR-0001](adr/0001-run-tools-as-subprocesses.md)). The `Dockerfile` builds or downloads them.

The external systems are behind traits, thus the tests need no network and no tools: `Nexus` and `Http` (`src/nexus/`),
`Runner` (`src/tools.rs`), `Tts` (`src/voices/tts.rs`) and `Cloner` (`src/voices/cloning.rs`).

## Where to start for a change

| Change | Files |
| --- | --- |
| A command-line option | `src/main.rs` (the doc comments are the `--help` text) |
| A pipeline step | `Step` and `Pipeline::run` in `src/pipeline/mod.rs`, then `steps.rs` or `openmw.rs` |
| How a mod is extracted or installed | `src/archives.rs`, `src/install.rs`, `src/fomod.rs` |
| What mwpipe writes to `openmw.cfg` | `src/pipeline/openmw.rs`, `src/openmw_cfg.rs` |
| The arguments of an external tool | `src/tools.rs` |
| A call to Nexus | `src/nexus/` |
| The syntax of a mod list | `src/modlist.rs` |
| A setting of `voices.toml` | `src/voices/config.rs` |
| The spoken text | `src/voices/text.rs`, `src/voices/english.rs`, `src/voices/pronunciation.rs` |
| A tool version | `Dockerfile` (usually, Renovate does this) |

## Structure

A module belongs to a flow or is shared. A shared module does not use a module of a flow
([ADR-0009](adr/0009-module-boundaries.md)). `tests/architecture.rs` checks the rules.

| Path | Contents |
| --- | --- |
| `src/main.rs` | The binary: it declares the modules. Arguments (clap). |
| `src/pipeline/` | `Pipeline`, `Workspace` and the driver `run` (`mod.rs`), fetch, download and install (`steps.rs`), the openmw.cfg and tool steps (`openmw.rs`), plugin files (`plugins.rs`), the voices step (`voices.rs`, `voices/`). |
| `src/downloads.rs` | `DownloadCache`: the archives in the downloads directory, the MD5 cache and the removal of duplicates. |
| `src/nexus/` | The Nexus APIs behind the trait `Nexus`; HTTP and downloads in `http.rs`. |
| `src/collection.rs`, `src/json.rs` | `collection.json`, `overrides.json` and the serde helpers for them. |
| `src/archives.rs`, `src/install.rs`, `src/fomod.rs` | Extraction, data folders and FOMOD installers. |
| `src/openmw_cfg.rs`, `src/tools.rs`, `src/textures.rs` | `openmw.cfg`, the external tools and the texture report. |
| `src/mlox.rs` | The pinned mlox rules for plox ([ADR-0010](adr/0010-pinned-mlox-rules.md)): download and SHA-256 check. |
| `src/tes3.rs`, `src/bsa.rs` | The readers for TES3 plugins (records and sub-records) and TES3 BSA archives. |
| `src/voices/` | The voices step (see [its design](design/voices.md#modules)). |
| `src/modlist.rs`, `src/publish/` | `build-collection`: a mod list to a collection (`resolve.rs`, `manifest.rs`). |
| `src/util/`, `src/settings.rs` | Errors, logging, paths, files, JSON files, URLs (one file for each; `util/mod.rs` re-exports all items); the settings and their defaults. |
| `src/testutil.rs` | Test helpers: `FakeClient` (no network), the fixture `dir`, `pipeline()`, `make_zip()`, `capture_reports()` (the reports in a buffer). |
| `tests.rs` in a module folder | The unit tests of that module. |
| `tests/architecture.rs` | The rules for the dependencies between the modules. |
| `tests/scripts/` | One test program with a module for each subject: tests for `mwpipe.sh`, `docker/`, `scripts/`, `compose.yaml`, the `Dockerfile` and the workflows. |
| `tests/voice-designer.test.js` | Tests for `scripts/voice-designer.html`. `tests/scripts/voice_designer.rs` starts them in a container with the image of `docker/node/Dockerfile` ([ADR-0022](adr/0022-test-the-voice-designer-with-node.md)). |
| `Dockerfile`, `docker/*.sh`, `docker/third-party.py` | The program image, and the image with the source code and the licences of its contents ([ADR-0021](adr/0021-third-party-licences.md)). |
| `docker/tts/` | audio.cpp: the start script of the TTS services in `compose.yaml` ([ADR-0023](adr/0023-audio-cpp-as-default-tts-server.md)), and the access check for a rented GPU ([ADR-0024](adr/0024-audio-cpp-on-a-rented-gpu.md)). |
| `docker/localai/` | The LocalAI image for a rented GPU: the guard script ([ADR-0015](adr/0015-localai-admin-guard.md)), the pinned TTS model and its backend ([ADR-0016](adr/0016-pinned-localai-model.md)). |
| `scripts/` | Python scripts for the user on the host: the cost of the voices (`voices-cost.py`), a pod on RunPod (`runpod-audio-cpp.py`, `runpod-localai.py`, with the shared code in `runpod_common.py`), the designed voices (`import-voicedesign-models.py`, `voice-designer.html`). |
| `data/` | Files that the binary contains (Lumenaire defaults, the pin of the mlox rules). |
| `modlists/`, `config/` | The mod lists of the maintainer and the example configuration. |

mwpipe was a Python program before the Rust rewrite (#40). Some helpers in `src/util/` still split lines and URLs as
Python does (`split_lines`, `UrlParts`).

## Data

mwpipe keeps its data in three directories: cache, state and config. The user guide lists
[their contents](user-guide.md#directories). Some files are important for a change:

| File | Use |
| --- | --- |
| `<state>/current.json` | The collection that the next `run` uses |
| `<state>/manifest.json` | The installed mods, each with a `spec_hash` of its archive and its install choices. A different hash makes mwpipe install the mod again. |
| `<state>/voices.json` | The voice files of the last run, each with its key in the cache. An empty key marks a file whose audio `voices forget` removed from the cache. |
| `<cache>/archives.json` | The downloaded archives by mod ID and file ID. If it is lost, mwpipe finds the files in `downloads/` by name and size. |

## Nexus APIs

| Call | API |
| --- | --- |
| collection revision and archive link | GraphQL v2 (v3 cannot read collections) |
| download links | REST v3 `mod-file-versions/{id}/download-link` (Experimental) |
| mod name, version, primary file | REST v3 `mods/{id}`, `mod-file-versions/{id}` |
| upload and create a collection | REST v3 `uploads`, `collections` |
| Premium check, download fallback | REST v1 (fallback on v3 404, 410 or 5xx) |

Manifests can use camelCase keys (`modId`) or snake_case keys (`mod_id`).

## Design documents

The [decision records](adr/README.md) say why the project is as it is. `docs/design/` has the longer notes:

| Document | Contents |
| --- | --- |
| [The voices step](design/voices.md) | The design of the step as it is now. Keep it correct when you change the step. |
| [Comparison with Morrowind Voice Generator](design/morrowind-voice-generator.md) | Research, 2026-12-19. The base of ADR-0017. |
| [Results of the voices spike](design/voices-spike-results.md) | Research, 2026-12-20. Measurements for ADR-0017, ADR-0018 and ADR-0019. |
| [An index for the scan of the voices step](design/voices-scan-index.md) | Research, 2026-12-19. |
| [Audit of `rusty_mp3`](design/rusty-mp3-audit.md) | Research, 2026-12-19. An option that ADR-0019 did not select. |
| [Replace tes3cmd with a cleaner in Rust](design/tes3cmd-in-rust.md) | Research, 2026-12-08. Not planned. |

A research note shows the state on its date.
