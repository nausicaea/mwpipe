# ADR 0008: Keep plox, and do not replace it with libloot

## Status

Accepted. Date: 2026-12-07.

## Context

mwpipe sorts the plugins with plox (`--sort`, `src/tools.rs`). We examined if libloot (the library of LOOT)
can replace plox.

**libloot.** libloot is a Rust library on crates.io, with wrappers for C++, Python and Node.js. Its README
lists OpenMW as a supported game. It has no command-line program. It uses the GPL-3.0.

**The sort rules.** No LOOT masterlist for OpenMW is available. For OpenMW, libloot must use the masterlist for
Morrowind. plox uses the mlox rules (`DanaePlays/mlox-rules`) for Morrowind and OpenMW. We counted the rules in
the masterlist branch `v0.29` of `loot/morrowind` and in `base_rules*.json` and `user_rules*.json` of the plox
branch `main`:

| Rules | LOOT masterlist (Morrowind, v0.29) | plox (mlox rules) |
| --- | --- | --- |
| Order rules | 215 `after` relations in 86 plugin entries, 6 groups | 6,170 order relations (4,365 base, 1,805 user) |
| Conflicts | 14 `inc` | 1,828 `Conflict` |
| Requirements | 4 `req` | 654 `Requires` |
| Patches | 0 | 300 `Patch` |
| Notes | 25 `msg` | 482 `Note` |

The mlox rules have approximately 29 times more order relations. The large data files of the LOOT
repository (`*_plugins.tsv`, approximately 41,000 plugins) contain only URLs, CRCs, file sizes and
descriptions. They contain no sort rules.

**The licence.** mwpipe uses the Unlicense. If mwpipe links libloot, the mwpipe binary must also use the GPL.
ADR 0001 does not permit this: mwpipe starts GPL tools as subprocesses. libloot has no program to start.

**The interfaces.** These parts of mwpipe use the plox and mlox rule format:

- `plox_rules` in `overrides.json`
- the order rule `! first.esm < second.esm` in the mod lists (`modlists/`)
- `--sort plox`
- the cache folder `plox/mlox`

The rule formats of LOOT and mlox are different. A migration of user rules cannot be fully automatic.

## Decision

mwpipe keeps plox to sort the plugins. It does not use libloot.

## Consequences

- The load order continues to use the mlox rules of the Morrowind and OpenMW community.
- The command-line interface, `overrides.json` and the mod list format do not change.
- mwpipe does not get a GPL dependency or a wrapper program to maintain.
- mwpipe does not get the LOOT features (for example groups, Bash Tags and cleaning data). These features
  have few entries for Morrowind.
- Examine libloot again if one of these conditions occurs:
  - A LOOT masterlist for OpenMW, or a Morrowind masterlist with more rules than mlox, becomes available.
  - A LOOT command-line program with a licence that mwpipe can use becomes available.
