# ADR 0009: Make the module boundaries clear, and do not use the full DDD patterns

## Status

Accepted. Date: 2026-12-08.

## Context

We examined a refactor of mwpipe to domain-driven design (DDD).

**The size.** mwpipe has approximately 9,900 lines of Rust (with the tests) and one binary. Most of the code
moves files, extracts archives and starts tools. It has few business rules.

**What is already correct.**

- The modules follow the domain: `pipeline/` installs a collection, `modlist.rs` and `publish/` make a
  collection, `collection.rs` is the collection model.
- The external systems are behind traits: `Nexus`, `Http` (`src/nexus/`) and `Runner` (`src/tools.rs`).
  The tests use fakes of these traits.
- The code uses the domain words (collection, revision, mod, data folder, plugin, load order) in the same
  way in all modules.

**The problems.**

1. The modules had a circular dependency: `nexus` used `publish::V3Manifest`, and `publish` uses `nexus`.
2. `publish` makes a `Pipeline` with scratch settings to download and install archives.
3. `Pipeline` holds the settings, the options, the Nexus client, the runner, the overrides and the MD5 cache.
   Each step is a method of `Pipeline` and can use all of these. Each new step makes `Pipeline` larger.
4. `src/util.rs` contains unrelated functions: errors, logging, safe paths, hashes and file operations.

**The costs of the full DDD patterns.** Aggregates, repositories and domain events need many new types.
mwpipe has no database and no rule of consistency across transactions for these types to protect. A domain
model without serde needs mapping code for `collection.json`, `overrides.json` and the state files. These
formats, `spec_hash` and `util::py_json` must not change (see AGENTS.md). An error in the mapping makes
mwpipe install all mods again.

## Decision

mwpipe does not use the tactical DDD patterns (aggregates, repositories, domain events, a domain model
separate from the serde types).

mwpipe has two flows and a shared part:

| Part | Modules |
| --- | --- |
| Install a collection | `pipeline/`, `install.rs`, `fomod.rs`, `openmw_cfg.rs`, `tools.rs`, `textures.rs` |
| Make a collection | `modlist.rs`, `publish/` |
| Shared | `collection.rs`, `json.rs`, `nexus/`, `downloads.rs`, `archives.rs`, `settings.rs`, `util.rs` |

These rules apply:

- A shared module does not use a module of a flow.
- `nexus` contains the types of the Nexus wire format, for example the v3 `collection_manifest`.

We do these steps, each in a separate pull request with no change in behaviour:

1. Remove the circular dependency: move the v3 manifest types from `publish` to `nexus`.
2. Split `Pipeline`: move the MD5 cache and the archive index to a separate type, and give each step only
   the parts that it needs.
3. Give `publish` a download and install function that does not need a `Pipeline`.
4. Split `src/util.rs` into modules for errors and logging, safe paths, and file operations.
5. Add newtypes (for example for mod IDs, file IDs and MD5 values) where the code mixes these values. Use
   `#[serde(transparent)]` so that the JSON files do not change.

`tests/architecture.rs` checks the rules for the dependencies between the modules. Each step adds its rules
to this test.

## Consequences

- The dependencies between the modules go in one direction. The test finds a new circular dependency.
- New steps (for example a step that makes voice files) are easier to add and to test.
- The JSON files, `spec_hash` and the command-line interface do not change.
- The serde types are also the domain types. A change of a JSON format can have an effect on the logic.
  The tests of the JSON files find such changes.
- Examine the DDD patterns again if mwpipe gets a database, a server, or more than one process that changes
  the same state.
