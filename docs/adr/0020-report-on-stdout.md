# ADR-0020: Write the reports on stdout (as tables or JSON) and the log on stderr

- Status: Accepted
- Date: 2026-12-19

## Context

mwpipe writes all its output with `log` (`env_logger` on stderr), with a progress bar. Some messages are
diagnostics: the steps, the warnings and the errors. Other messages are reports for the user: the counts of the
voices step for each source and voice, the estimate of the time, the texture report and (from ADR-0017) the
changed lines. Each line of a report has the prefix of the log (time, level, module), and the columns of the
tables do not align when a name is longer than its column. `scripts/voices-cost.py` must read the estimate
from the log (`2>&1 |`).

## Options

1. Keep all output in the log, and only make the columns wider.
2. Write the reports on stdout as tables with no log prefix, and keep the diagnostics and the progress bar on
   stderr.
3. Option 2, and also a JSON format of the reports (`--json`).

## Decision

We use option 3, because `scripts/voices-cost.py` already needs a format that a script can read.

- A report is a table of text on stdout. Each column has the width of its longest value. The numbers align on
  the right.
- The log, the warnings, the errors and the progress bar stay on stderr. `-v` changes only the log.
- The log has one line at info level that tells where a report starts, for a user who reads only stderr.
- The global flag `--json` replaces the tables with one JSON object on stdout at the end of the command. The
  reports derive `serde::Serialize`, thus this needs no new crate. `docs/voices-guide.md` gives the fields.
- `scripts/voices-cost.py` reads the JSON: `./mwpipe.sh --dry-run --json voices | scripts/voices-cost.py 0.22`.
- The progress bar and the reports do not write at the same time: the step writes its reports before it makes
  the audio or after it, and the progress bar is visible only while it makes the audio. A line on stdout first
  clears the bar, as a line of the log does now. Thus `--progress` and `--json` can be used together.

## Consequences

- Good: The tables are easy to read, and a user can save a report with `> report.txt`.
- Good: Scripts read the reports as JSON, without the log and without the text of the tables.
- Bad: The output of a run changes. `README.md`, `docs/voices-guide.md` and `scripts/voices-cost.py` must change
  with the code.
- Bad: The fields of the JSON become an interface. As for the files in the state directory, a change needs a
  reason in the pull request.
