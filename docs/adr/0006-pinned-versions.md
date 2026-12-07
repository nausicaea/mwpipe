# ADR 0006: Use pinned mod versions, and do not check for updates

## Status

Accepted. Date: 2026-12-07.

## Context

Some tools (for example, umo) download the newest file of a mod when they run. Then two installs of the same
list can give different results.

## Decision

mwpipe installs the files that the collection or the mod list names. It does not look for newer versions of a
mod.

## Consequences

- A pinned list gives the same result each time. mwpipe verifies each archive by its MD5.
- An update is a decision of the author of the list. To update a mod, change the file ID in the mod list and
  make a new revision of the collection.
- A list can point to a file that the mod author removed from Nexus. Then the author of the list must change
  the list.
