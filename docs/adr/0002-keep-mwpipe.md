# ADR-0002: Keep mwpipe, and do not replace it with an existing mod manager

- Status: Accepted
- Date: 2026-12-07

## Context

| Tool | Why it does not replace mwpipe |
| --- | --- |
| umo and momw-configurator | See ADR-0003. |
| portmod | It uses its own package repository, not Nexus collections. |
| Mod Organizer 2 | It runs on Windows (or with Wine) and does not fully support OpenMW. |
| Limo, LAME, Nerevarine Organizer | GUI managers. No Nexus collections and no post-processing tools. |
| Nexus Mods App | It does not support Morrowind (as of 2025). |

No tool installs a Nexus collection for OpenMW on Linux without a GUI, runs the post-processing chain, makes
a collection from a text mod list, and runs again safely in a pinned Docker image.

## Decision

Keep mwpipe and continue to develop it.

## Consequences

- Bad: One person maintains mwpipe. The tools of Modding-OpenMW.com have a community.
- Bad: mwpipe has no GUI and no dependency resolution (ADR-0005, ADR-0006).
