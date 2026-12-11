# ADR-0005: Do not resolve dependencies between mods

- Status: Accepted
- Date: 2026-12-07

## Context

Some mod managers (for example portmod) install the dependencies of a mod. In mwpipe, the author of the
collection or the mod list selects the mods.

## Decision

mwpipe does not find or install dependencies. The author of the list is responsible for them.

## Consequences

- Good: mwpipe needs no dependency data and no resolver.
- Bad: mwpipe does not show a missing dependency. OpenMW shows a missing master when it starts.
