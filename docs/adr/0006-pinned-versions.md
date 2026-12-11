# ADR-0006: Use pinned mod versions, and do not check for updates

- Status: Accepted
- Date: 2026-12-07

## Context

Some tools (for example umo) download the newest file of a mod. Then two installs of one list can be
different.

## Decision

mwpipe installs the files that the list names, and verifies each by MD5. It does not look for newer files.

## Consequences

- Good: A list gives the same result each time.
- Bad: To update a mod, the author changes the file ID and makes a new revision of the collection.
- Bad: If a mod author removes a file from Nexus, the author of the list must change the list.
