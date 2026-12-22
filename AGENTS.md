# Instructions for coding agents

This file gives the additional rules for AI coding agents that change mwpipe. mwpipe is a Rust command-line program
that installs a Nexus Mods collection for OpenMW.

## Read before you change the code

1. Read [CONTRIBUTING.md](CONTRIBUTING.md). Its checks and its rules also apply to agents.
2. Read [docs/architecture.md](docs/architecture.md): the structure of the code, and the files for each type of change.
3. Read the user documentation of the part that you change. The [README](README.md#documentation) has a list.
4. Read [SECURITY.md](SECURITY.md) before you change the archive extraction, the Nexus client or the
   container settings.
5. Read the decision records in [docs/adr/](docs/adr/README.md) before you propose a large change.

## Complete a change

1. Do the checks of CONTRIBUTING.md. Make sure that they pass without warnings.
2. Do not change the version number or `CHANGELOG.md`. The maintainer does this with `cz bump`.
