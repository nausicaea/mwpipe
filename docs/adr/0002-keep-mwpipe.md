# ADR 0002: Keep mwpipe, and do not replace it with an existing mod manager

## Status

Accepted. Date: 2026-12-07.

## Context

We examined if an existing tool can do the work of mwpipe:

| Tool | Why it does not replace mwpipe |
| --- | --- |
| umo and momw-configurator (Modding-OpenMW.com) | See [ADR 0003](0003-do-not-use-umo.md). |
| portmod | It uses its own package repository, not Nexus collections. |
| Mod Organizer 2 | It runs on Windows (or with Wine) and does not fully support OpenMW. |
| Limo, LAME, Nerevarine Organizer | GUI managers. They do not install Nexus collections and do not run the post-processing tools. |
| Nexus Mods App | It does not support Morrowind (as of 2025). |

No other tool does all of these:

- install a Nexus collection for OpenMW on Linux, without a GUI, from a URL;
- run the full post-processing chain after the install;
- make a Nexus collection from a mod list in a text file (`build-collection`);
- run in a pinned Docker image, and run again safely.

## Decision

Keep mwpipe and continue to develop it.

## Consequences

- One person maintains mwpipe. The mod lists and tools of Modding-OpenMW.com have a community.
- The examined tools have functions that mwpipe does not have, for example dependency resolution (portmod)
  and a GUI. [ADR 0005](0005-no-dependency-resolution.md) and [ADR 0006](0006-pinned-versions.md) give the
  functions that mwpipe does not add.
