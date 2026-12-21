# Contributing

mwpipe is a Rust program. It runs in Docker.

## Procedure: prepare the development environment

1. Install [rustup](https://rustup.rs/). The file `rust-toolchain.toml` gives the Rust version. `rustup`
   installs it automatically at the first `cargo` command.
2. Install Docker (or Podman) with Compose. You need it to build the image and to test the complete
   pipeline.
3. Install the Git hooks. They check the commit messages:

   ```bash
   pipx run pre-commit install --hook-type commit-msg --hook-type pre-push
   ```

## Procedure: build and start

1. Build and start mwpipe outside Docker:

   ```bash
   cargo run -- --help
   ```

2. Build the image and start mwpipe in Docker (see [README.md](README.md) for the setup):

   ```bash
   ./mwpipe.sh --help
   ```

   If the release image of `compose.yaml` is on your computer, Compose uses it again. Compose does not see a
   change in the source code.
   To build the image of your branch at each run, copy the example override file. Docker Compose reads
   `compose.override.yaml` automatically, and Git ignores it:

   ```bash
   cp compose.override.example.yaml compose.override.yaml
   ```

   The file gives the image the name `mwpipe:dev` and sets `pull_policy: build`. Thus the local build does
   not get the tag of the release image. The Docker build cache makes a build without changes fast.

Use `--dry-run` to see the changes to `openmw.cfg` before mwpipe writes them. The Docker build keeps the
compiled dependencies in a BuildKit cache. `docker builder prune` deletes this cache.

## Procedure: do the checks before a pull request

1. Format the code:

   ```bash
   cargo fmt --all
   ```

2. Do the lint checks:

   ```bash
   cargo clippy --all-targets --locked -- -D warnings
   ```

3. Do the tests. They do not use the network:

   ```bash
   cargo test --locked
   ```

4. Examine the dependencies for known vulnerabilities:

   ```bash
   cargo audit --deny warnings
   ```

CI does the same checks. It also builds the image. A pull request does not publish the image.

## Dependency updates

The external versions are in annotated `ARG` lines in the `Dockerfile`. Renovate updates them, the Rust
version and the crates (`renovate.json5`). `tes3cmd` is pinned to a commit. The Alpine packages are not
pinned: the digest of the base image changes them.

When Renovate changes the version of GOCoverify, Lumenaire or 7-Zip, the `renovate-hashes` workflow adds a
commit with the new SHA-256 values. It changes only the values of the tool whose version changed. If the zip
of an unchanged version changes, the build stops. To get the values by hand, run
`docker/fetch-gitlab-tool.sh --print-sha256 NAME VERSION`. The same workflow sets the date and the hashes of
the mlox rules in `data/mlox-rules.txt` (ADR-0010).

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/). Examples:

- `feat(build-collection): find the collection to update by slug or URL`
- `fix(install): keep the FOMOD choices of a mod with one step`
- `feat(modlist): add Waters of Morrowind to Fetcher's Almanac`

You can use `pipx run --spec commitizen cz commit` to write the message.

## Procedure: make a release

1. Make sure that CI passes on `main`.
2. Increase the version in `Cargo.toml` and `Cargo.lock`, set the same version as the image tag in
   `compose.yaml`, and update the changelog:

   ```bash
   pipx run --spec commitizen cz bump
   ```

3. Push the commit and the tag:

   ```bash
   git push --follow-tags
   ```

4. The workflow `docker.yml` builds the image for the `vX.Y.Z` tag. It pushes the image to
   `ghcr.io/nausicaea/mwpipe`, adds a provenance attestation and signs the image with cosign.

## Rules

- Add tests for each change. Add a test for each security control.
- Do not add real API keys or personal data to the repository. Use synthetic test data.
- Pin each external tool in the `Dockerfile` by commit or by SHA-256.
- Write the documentation in ASD-STE100 (see [docs/writing-style.md](docs/writing-style.md)).
- Write an ADR for each important decision (see [docs/adr](docs/adr/README.md)).
- A contribution is in the public domain, as the rest of the project ([UNLICENSE](UNLICENSE)).
