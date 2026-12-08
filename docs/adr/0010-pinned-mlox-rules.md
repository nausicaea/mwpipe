# ADR 0010: Pin the mlox rules of plox to a commit

## Status

Accepted. Date: 2026-12-08.

## Context

plox sorts the load order with the mlox rules (ADR 0008). Each time plox runs, it downloads `mlox_base.txt`
and `mlox_user.txt` from the `main` branch of `DanaePlays/mlox-rules`. A security audit of the
post-processing tools found these problems:

- The rules are not pinned. Two runs of `--sort plox` with the same plugins can give different load orders.
  This is the problem that ADR 0006 prevents for the mods.
- plox does not verify the rules, and it does not examine the HTTP status. An error page can replace the
  rules.
- The network code of plox uses an old lock file. `cargo audit` shows 29 advisories in it (reqwest, h2,
  openssl, rustls and others).

The mlox-rules repository has no licence. Thus the published image must not contain the rules files.

## Decision

mwpipe pins the mlox rules to a commit in `data/mlox-rules.txt`, with the date of the commit and the
SHA-256 of each file. Before plox sorts, mwpipe downloads the two files of this commit from
`raw.githubusercontent.com` with its own HTTP client, verifies their SHA-256 and keeps them in the cache.
mwpipe runs plox with `--no-download`. The log shows the date and the URL of the rules.

Renovate updates the commit (`git-refs`). The `renovate-hashes` workflow then sets the date and the SHA-256
values (`docker/update-tool-hashes.sh`).

## Consequences

- The same version of mwpipe sorts with the same rules. A change of the rules is a pull request that a
  person can examine.
- plox does not use the network. Its old network code is no longer part of the attack surface.
- New rules come only with a new version of mwpipe. Users get new rules later than with plox alone.
- `--sort plox` needs `raw.githubusercontent.com` once for each new commit. After that, the cache is
  sufficient.
- The image does not contain the rules. Each user downloads them, as plox did.
