# ADR-0004: Do not generate navigation meshes

- Status: Accepted
- Date: 2026-12-07

## Context

`openmw-navmeshtool` makes the navigation meshes before the game starts. This can take a very long time.
OpenMW also makes them while the game runs.

## Decision

mwpipe does not run `openmw-navmeshtool`.

## Consequences

- Good: An install takes no time for navigation meshes.
- Bad: A user who wants the meshes in advance runs the tool manually.
