# ADR 0004: Do not generate navigation meshes

## Status

Accepted. Date: 2026-12-07.

## Context

The guides of Modding-OpenMW.com can run `openmw-navmeshtool` after the install. The tool makes the
navigation meshes before the game starts.

- The generation can take a very long time.
- OpenMW already generates the navigation meshes while the game runs. The user can control this in the OpenMW
  settings and launcher.

## Decision

mwpipe does not run `openmw-navmeshtool`.

## Consequences

- An install does not take more time for navigation meshes.
- A user who wants the meshes before the game starts runs `openmw-navmeshtool` manually.
