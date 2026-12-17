# ADR-0014: Put the voice files of each source plugin into a data directory of its own

- Status: Accepted
- Date: 2026-12-14
- Supersedes: the single output directory of ADR-0011

## Context

ADR-0011 put all files of the voices step into one data directory, `GeneratedVoices/`. Users want to see and
control the files of each source: the base game (`Morrowind.esm`, `Tribunal.esm`, `Bloodmoon.esm`), Tamriel
Rebuilt or another mod. For example, they want to turn off the voices of one mod, or to know which mod needs
most of the TTS time. The voices step runs for hours on a rented GPU, thus the users also want an estimate of
the time and the cost for each source before a long run.

The source of a line is the plugin that adds its INFO record first. A later plugin that changes the text (for
example Patch for Purists) does not change the source. Each info ID has one source, thus the files of two
sources never have the same path.

## Options

1. Keep one output directory, and only report the counts for each source.
2. Put the files of each source into `GeneratedVoices/<plugin file name>.voices/`, each with its own `data=` line.

## Decision

We use option 2. The directory name is the file name of the plugin, with its extension, and `.voices`
(`Bloodmoon.esm.voices`), thus two plugins with the same stem do not share a directory. The directory name must
not end with a plugin extension: plox and gocoverify take such a `data=` directory for a plugin (mwpipe 1.11 used
the plugin name alone). `configure` and the voices step give the old directories the new name. The manifest
records the source, not the directory, thus it stays the same. The `data=` lines of the sources are the last lines.
The manifest (`<state>/voices.json`) records each file with its source. The step moves the files of
the old layout: it removes the old files of the manifest and puts the files into the source directories again
from the cache. It also replaces the old `data=` line.

With `limit` in `[lines]`, a run takes a sample from all parts of the load order, not the first texts. Each
run measures the time of its texts and saves the rate in `<state>/voices-rate.json`. A dry run uses this rate
to estimate the hours for each source. `scripts/voices-cost.py` multiplies the hours by a price.

## Consequences

- Good: A user can turn off the voices of one source in `openmw.cfg`, and the log shows the size of each source.
- Good: A test run gives a typical rate, and a dry run gives the time of each set of settings.
- Bad: `openmw.cfg` has more `data=` lines.
- Bad: The first run after the update copies all files from the cache again.
