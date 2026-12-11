# ADR-0001: Run the post-processing tools as subprocesses

- Status: Accepted
- Date: 2026-12-07

## Context

mwpipe runs plox, delta_plugin, GOCoverify, Lumenaire and tes3cmd. No tool has a library that mwpipe can
link easily:

- delta_plugin has its logic in private modules of `main.rs`.
- GOCoverify and Lumenaire are Go programs with `internal/` packages. A link needs forks, cgo and FFI.
- The library entry point of plox is its command line, with its own HTTP client.

delta_plugin, GOCoverify and Lumenaire use the GPL-3.0. A static link makes the mwpipe binary GPL, but mwpipe
uses the Unlicense.

## Decision

mwpipe starts the tools as subprocesses (`src/tools.rs`). It does not link to them.

## Consequences

- Good: The `Runner` trait lets the tests replace the tools.
- Good: mwpipe gets no GPL code, no second HTTP client and no network path that the tests cannot replace.
- Bad: mwpipe knows only the exit code and the output files of a tool.
