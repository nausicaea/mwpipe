# Contributing

mwpipe is a Rust program. It runs in Docker. Start here:

1. Install mwpipe as a user ([README](README.md#quick-start)), or do only the tests: they need no game and no account.
2. [Prepare the development environment](#procedure-prepare-the-development-environment).
3. Find the code for your change in [docs/architecture.md](docs/architecture.md).
4. Read the [rules](#rules), and [do the checks](#procedure-do-the-checks-before-a-pull-request).

## Procedure: prepare the development environment

1. Install [rustup](https://rustup.rs/). The file `rust-toolchain.toml` gives the Rust version. `rustup`
   installs it automatically at the first `cargo` command.
2. Install Docker (or Podman) with Compose. You need it to build the image, to test the complete
   pipeline and to do the tests of the voice designer. With Podman, make the command `docker` available
   (`podman-docker`).
3. Install Python 3.9 or later. The tests of the scripts use it, without packages.
4. Install the Git hooks. They check the commit messages:

   ```bash
   pipx run pre-commit install --hook-type commit-msg --hook-type pre-push
   ```

## Procedure: build and start

1. Build and start mwpipe outside Docker:

   ```bash
   cargo run -- --help
   ```

2. Build the image and start mwpipe in Docker (first make `.env`, see the [README](README.md#quick-start)):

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

3. Do the tests. Docker must run. The tests do not use the network, but the first run pulls the image of Node.js:

   ```bash
   cargo test --locked
   ```

4. Examine the dependencies for known vulnerabilities:

   ```bash
   cargo audit --deny warnings
   ```

5. Examine the licences of the dependencies (`cargo install cargo-deny`):

   ```bash
   cargo deny --locked check licenses
   ```

CI does the same checks. It also builds the image. A pull request does not publish the image.

## Rules

Compatibility:

- Do not change the command-line interface, the JSON files in the state and cache directories, or the
  Docker usage without a reason in the pull request. Users run mwpipe again on old state.
- Do not change `spec_hash` without a reason in the pull request. A change makes mwpipe install all mods again.
- Use the formats of `serde` and `serde_json` for the state files.

Security (the design is in [SECURITY.md](SECURITY.md)):

- Treat archives, `collection.json` and the Nexus answers as untrusted. Keep each path inside its folder
  (`util::safe_join`, `util::is_inside`) and keep the size limits.
- Send the API key only to `api.nexusmods.com`. Do not log the key. Do not add a flag that takes the key.
- Do not add real API keys or personal data to the repository. Use synthetic test data.
- Pin each external tool in the `Dockerfile` by commit or by SHA-256.

Code and tests:

- Add tests for each change. Add a test for each security control.
- Tests do not use the network (only the pull of the pinned image of Node.js). Use `FakeClient` or a fake `Http`.
- Write a test that checks one function with several inputs as an rstest table: `#[rstest]` with `#[case]`
  (or `#[values]`). Use the fixture `testutil::dir` for a temporary directory.
- Add a rule to `tests/architecture.rs` when you add a module boundary.
- Keep the dependencies few. Give a reason in the pull request for each new crate.
- Write the scripts in `scripts/` in Python 3.9 or later with the standard library only. macOS has Python 3.9
  with the Xcode Command Line Tools. `tests/scripts/syntax.rs` checks the syntax for Python 3.9.
- Keep the voice designer in one HTML file without packages. Test its functions in `tests/voice-designer.test.js`
  ([ADR-0022](docs/adr/0022-test-the-voice-designer-with-node.md)). If you have Node.js, you can also start them
  directly: `node --test tests/voice-designer.test.js`.

Licences (the reasons are in [ADR-0021](docs/adr/0021-third-party-licences.md)):

- Do not copy code or data from a project with a licence that has conditions. The source code of mwpipe is in the
  public domain.
- If a crate has a licence that `deny.toml` does not permit, ask the maintainer.
- When you add a program to the `Dockerfile`, add its licence files to the program image and its source code to the stage
  `sources`. Update [THIRD-PARTY.md](THIRD-PARTY.md).

Documentation:

- Write the documentation, the `--help` text and the log messages in ASD-STE100 (see
  [docs/writing-style.md](docs/writing-style.md)).
- Update the user documentation when you change the behaviour that a user sees. Write each fact in one place, and
  link to it from other places.
- Write an ADR for each important decision (see [docs/adr](docs/adr/README.md)).

A contribution is in the public domain, as the rest of the project ([UNLICENSE](UNLICENSE)).

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/). Examples:

- `feat(build-collection): find the collection to update by slug or URL`
- `fix(install): keep the FOMOD choices of a mod with one step`
- `feat(modlist): add Waters of Morrowind to Fetcher's Almanac`

You can use `pipx run --spec commitizen cz commit` to write the message.

## For the maintainer

### Dependency updates

The external versions are in annotated `ARG` lines in the `Dockerfile`. Renovate updates them, the Rust
version and the crates (`renovate.json5`). `tes3cmd` is pinned to a commit. The Alpine packages are not
pinned: the digest of the base image changes them.

When Renovate changes the version of GOCoverify, Lumenaire or 7-Zip, the `renovate-hashes` workflow adds a
commit with the new SHA-256 values. It changes only the values of the tool whose version changed. If the zip
of an unchanged version changes, the build stops. To get the values by hand, run
`docker/fetch-gitlab-tool.sh --print-sha256 NAME VERSION`. The same workflow sets the date and the hashes of
the mlox rules in `data/mlox-rules.txt` (ADR-0010).

### Procedure: make a release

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

4. The workflow `docker.yml` builds the image for the `vX.Y.Z` tag (linux/amd64 and linux/arm64), and an image with the
   source code (`X.Y.Z-source`). It pushes them to `ghcr.io/nausicaea/mwpipe`, adds a provenance attestation and signs them with cosign.

Each push to `main` also publishes the two images with an attestation, but without a signature. If you delete an image
from the registry, delete its source image too, but never the source image alone.
