# ADR-0008: Keep plox, and do not replace it with libloot

- Status: Accepted
- Date: 2026-12-07

## Context

mwpipe sorts the plugins with plox and the mlox rules (`--sort`). libloot, the library of LOOT, supports
OpenMW, but:

- No LOOT masterlist for OpenMW exists. The Morrowind masterlist (v0.29) has 215 order relations. The mlox
  rules have 6,170 order relations, 1,828 conflicts, 654 requirements and 300 patches.
- libloot uses the GPL-3.0 and has no program to start. Thus ADR-0001 does not permit it.
- `plox_rules` in `overrides.json`, the `!` order rules in the mod lists and the cache use the mlox format.
  A migration of user rules cannot be fully automatic.

## Decision

mwpipe keeps plox. It does not use libloot.

## Consequences

- Good: The load order uses the community mlox rules. The interfaces do not change.
- Bad: mwpipe does not get the LOOT features (groups, Bash Tags, cleaning data). They have few Morrowind
  entries.
- Examine libloot again if a better masterlist, or a LOOT program with a usable licence, becomes available.
