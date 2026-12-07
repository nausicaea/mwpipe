# ADR 0001: Run the post-processing tools as subprocesses

## Status

Accepted. Date: 2026-12-07.

## Context

mwpipe runs plox, delta_plugin, GOCoverify, Lumenaire and tes3cmd after the install. We examined if mwpipe
can link to these tools as libraries:

- delta_plugin has no library. Its `[lib]` target is only a proc-macro. All of its logic is in private modules
  of `main.rs`.
- GOCoverify and Lumenaire are Go programs. Their logic is in `internal/` packages, and other Go modules cannot
  import them. To link them, we would have to fork each tool, build it with cgo as a C archive and write FFI
  bindings.
- plox has a library, but its entry point `commands::sort` is the command line in a function. It reads its
  rules from the current directory and downloads them with its own HTTP client (reqwest).
- delta_plugin, GOCoverify and Lumenaire use the GPL-3.0. If mwpipe links them statically, the mwpipe binary
  must also use the GPL. mwpipe uses the Unlicense.

## Decision

mwpipe starts the tools as subprocesses (`src/tools.rs`). It does not link to them.

## Consequences

- The `Runner` trait lets the tests replace the tools.
- The `Dockerfile` pins each tool by commit or by SHA-256, and Renovate keeps the versions current.
- mwpipe does not get more dependencies, a second HTTP client or a network path that the tests cannot replace.
- mwpipe knows only the exit code and the output files of a tool. For closer integration, read the output
  files of the tools, or ask the upstream authors for a library API.
