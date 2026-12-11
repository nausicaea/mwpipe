# ADR-0009: Make the module boundaries clear, and do not use the full DDD patterns

- Status: Accepted
- Date: 2026-12-08

## Context

mwpipe has approximately 9,900 lines of Rust. Most code moves files, extracts archives and starts tools. The
modules already follow the domain, and the external systems are behind traits (`Nexus`, `Http`, `Runner`).

These problems existed:

1. `nexus` and `publish` used each other.
2. `publish` made a `Pipeline` with scratch settings to install archives.
3. `Pipeline` held all state, and each step could use all of it.
4. `src/util.rs` contained unrelated functions.

Aggregates, repositories and domain events need many types and mapping code for the JSON files. mwpipe has no
database to protect, and the JSON formats must not change (AGENTS.md).

## Decision

mwpipe does not use the tactical DDD patterns. It has two flows and a shared part:

| Part | Modules |
| --- | --- |
| Install a collection | `pipeline/`, `install.rs`, `fomod.rs`, `openmw_cfg.rs`, `tools.rs`, `textures.rs` |
| Make a collection | `modlist.rs`, `publish/` |
| Shared | `collection.rs`, `json.rs`, `nexus/`, `downloads.rs`, `archives.rs`, `settings.rs`, `util/` |

A shared module does not use a module of a flow. `nexus` contains the types of the Nexus wire format. The
refactor removes the four problems in steps with no change in behaviour, and adds newtypes with
`#[serde(transparent)]`. `tests/architecture.rs` checks the rules.

## Consequences

- Good: The dependencies go in one direction, and the test finds a new cycle.
- Good: New steps are easier to add and to test.
- Bad: The serde types are also the domain types. The JSON tests find a format change.
- Examine DDD again if mwpipe gets a database, a server, or more than one process that changes the state.
