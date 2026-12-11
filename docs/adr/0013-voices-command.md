# ADR-0013: Make the voices step a command of its own

- Status: Accepted
- Date: 2026-12-10
- Supersedes: the step in `run` of ADR-0011

## Context

ADR-0011 made the voices a step of `run` (`--voices`, `--steps voices`). This step is not like the other steps:
it runs for hours, users run it again and again to fill the cache, it has its own configuration
(`voices.toml`) and servers, and it needs only the installed collection. Its transfer commands
(`export-voices`, `import-voices`) were already top-level commands.

## Options

1. Keep the step in `run`.
2. Make `voices` a command at the level of `run` and `build-collection`, with the subcommands `generate`,
   `export` and `import`.

## Decision

We use option 2 (#70). `mwpipe voices` uses the driver of `run --steps voices`, with the same checks, output
and cache. The old forms still work, but they are hidden from `--help` and log a deprecation warning.

## Consequences

- Good: All voice functions are in one place in `--help`.
- Good: Old scripts continue to work.
- Bad: A later version must remove the deprecated forms. This changes the command-line interface.
