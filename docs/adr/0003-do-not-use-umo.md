# ADR-0003: Do not use umo

- Status: Accepted
- Date: 2026-12-07

## Context

The maintainer used umo, the mod list installer of Modding-OpenMW.com, before mwpipe. It had these problems:

1. `umo setup` registers a handler for `nxm://` and `momw://`. On macOS, this needs a separate `umo.app`.
2. The installation of umo and its tools pack broke easily.
3. Its mod lists use a format of Modding-OpenMW.com. They are hard to change and cannot become a Nexus
   collection.
4. Its customisation options were difficult to use.

## Decision

Do not use umo, and do not copy its design. mwpipe registers no protocol handler, needs only Docker, uses
Nexus collections and plain-text mod lists, and uses `config/overrides.json` for customisation.

## Consequences

- Bad: mwpipe does not get the community mod lists of Modding-OpenMW.com directly. It can import them.
