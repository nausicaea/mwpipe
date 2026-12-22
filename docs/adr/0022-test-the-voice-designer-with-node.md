# ADR-0022: Keep the voice designer in one HTML file, and test it with Node.js

- Status: Proposed
- Date: 2026-12-22

## Context

`scripts/voice-designer.html` has more than 1000 lines of JavaScript in one `<script>` element. It reads and writes WAV
files, calculates effects and speaks with a server. The repository had no tests for it and no JavaScript tools
([issue 144](https://github.com/nausicaea/mwpipe/issues/144)).

A user opens the page from the disk (`file://`). A browser does not load JavaScript modules from `file://`.

## Options

For the location of the script:

1. Keep the script in the HTML file.
2. Put the script into a separate file, which the page loads as a classic script.

For the tests:

1. Node.js with its own test runner (`node --test`) and a small replacement for the page elements.
2. A real browser (Playwright). It needs npm packages and a browser in CI.
3. A JavaScript engine as a Rust crate (for example `boa_engine`). It adds many crates.

## Decision

We keep the script in the HTML file, and we test it with Node.js.

- One file is easy to copy and to open. A separate file is not necessary for the tests: the test takes the text of the
  `<script>` element and runs it in a context of its own.
- `tests/voice-designer.test.js` contains the tests. `tests/scripts.rs` starts them, thus `cargo test` and CI
  include them.
- The tests use no packages and no network.

## Consequences

- Good: The audio functions, the requests and the messages of the page have tests.
- Good: No package manager, no lock file and no build step.
- Bad: `cargo test` needs Node.js. The test fails if Node.js is not installed. The runner image of CI has it.
- Bad: The tests do not check the layout or the behaviour of a real browser. Do this by hand after a change of the page.
- Bad: The Content Security Policy of the page has the SHA-256 of the script. Each change of the script needs a new hash.
  A test compares the hash and gives the new value.
