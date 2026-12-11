# ADR-0007: Keep `--clean`, and do not merge cells and dialogue with delta_plugin

- Status: Accepted
- Date: 2026-12-07

## Context

Two steps change dirty records:

- `delta` runs `delta_plugin merge`. By default it skips `Cell`, `Dialogue` and `DialogueInfo`
  (`--delta-skip`). Since version 0.24.1, this is also the default of delta_plugin, because its delta method
  does not work for these records. The guide of Modding-OpenMW.com also skips cells.
- `clean` (`--clean`) runs `tes3cmd clean` on the `.esp` plugins.

In one run of the maintainer, `tes3cmd clean` changed 5 of 29 plugins. It removed 19 dirty records. 14 of
them were cell and dialogue records that `delta` skips. They reset the changes of lighting mods and
dialogue fixes.

tes3cmd has had no change since 2016. mwpipe does not clean plugins with OpenMW Lua records (`LUAL`), cleans
only `.esp` plugins in the mod folders, and keeps the originals in `uncleaned-originals`. A rare risk stays:
tes3cmd can remove a copy of a record that the author put in on purpose.

## Decision

Keep the `clean` step and `--clean`. Keep the default `--delta-skip Cell,Dialogue,DialogueInfo`.

## Consequences

- Bad: Without `--clean`, the dirty cell and dialogue records stay in effect.
- Bad: The image keeps tes3cmd and Perl.
- If delta_plugin later merges cells and dialogue safely, write a new ADR about `--delta-skip` and `clean`.
