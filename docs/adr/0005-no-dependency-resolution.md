# ADR 0005: Do not resolve dependencies between mods

## Status

Accepted. Date: 2026-12-07.

## Context

Some mod managers (for example, portmod) find and install the dependencies of a mod. mwpipe installs a Nexus
collection or a mod list. The author of the collection or the list selects the mods.

## Decision

mwpipe does not find or install the dependencies of a mod. The author of the collection or the mod list is
responsible for the dependencies.

## Consequences

- mwpipe needs no dependency data and no resolver.
- If a list does not have a dependency, the install does not show it. OpenMW shows a missing master when it
  starts.
