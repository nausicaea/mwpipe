# ADR-0010: Pin the mlox rules of plox to a commit

- Status: Accepted
- Date: 2026-12-08

## Context

plox downloads the mlox rules from the `main` branch at each run. Thus the load order is not reproducible
(see ADR-0006). plox does not verify the files or the HTTP status, and its network code has 29 advisories in
`cargo audit`. The mlox-rules repository has no licence, so the image must not contain the rules.

## Decision

`data/mlox-rules.txt` pins a commit, its date and the SHA-256 of each file. mwpipe downloads and verifies the
files, keeps them in the cache, and runs plox with `--no-download`. Renovate updates the commit, and the
`renovate-hashes` workflow sets the date and the hashes.

## Consequences

- Good: One mwpipe version sorts with the same rules. A change of the rules is a pull request.
- Good: plox does not use the network.
- Bad: New rules come only with a new mwpipe version.
- Bad: Each user downloads the rules once for each commit.
