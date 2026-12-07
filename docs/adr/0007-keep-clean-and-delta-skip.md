# ADR 0007: Keep `--clean`, and do not merge cells and dialogue with delta_plugin

## Status

Accepted. Date: 2026-12-07.

## Context

mwpipe has two steps that change dirty records:

- `delta` runs `delta_plugin merge`. By default it skips the record types `Cell`, `Dialogue` and
  `DialogueInfo` (`--delta-skip`). The merged plugin does not have the records that are the same as in their
  masters, but only for the types that it merges.
- `clean` (optional, `--clean`) runs `tes3cmd clean` on the `.esp` plugins of the collection.

**Why delta_plugin skips cells and dialogue.** The documentation of delta_plugin says that the engine treats
Cell and Dialogue records in an unusual manner. Thus its method to make deltas does not work for merged
patches of these records. Cells contain object references that plugins can move or delete. Dialogue responses
(INFO) are linked to the previous and the next response. The delta_plugin changelog shows the history:

- Version 0.24.0 (2025-06-22) stopped to skip cells by default.
- Version 0.24.1 (2025-07-06) reverted this change and also added `Dialogue` and `DialogueInfo`. Since then,
  `delta_plugin` without arguments is `delta_plugin merge --skip Cell --skip Dialogue --skip DialogueInfo`.

The guide of Modding-OpenMW.com also tells users to skip cells: "omitting this will cause problems".

**Why cleaning is necessary.** A `mwpipe run` of the maintainer showed that `tes3cmd clean` changed 5 of 29
plugins. It removed:

| Dirty records | Count | Does `delta` fix them? | Effect |
| --- | --- | --- | --- |
| Interior light and water height that are the same as in the master (`CELL.AMBI`, `CELL.WHGT`) | 11 cells | No (cells are skipped) | They reset the changes of lighting mods in these cells. |
| Junk exterior cell | 1 | No (cells are skipped) | It can reset the cell data that an earlier plugin changed. |
| Dialogue responses that are the same as in the master (`INFO`) | 2 | No (dialogue is skipped) | They can reset dialogue fixes, for example of Patch for Purists. |
| Other records that are the same as in the master (`BODY`, `LEVC`) | 5 | Yes | Small, because the merged plugin loads last. |

The log showed no "evil GMSTs".

Most dirty records were of the types that `delta` skips. The guide of Modding-OpenMW.com also tells users to
clean the plugins with `tes3cmd clean`.

**The risk of tes3cmd.** tes3cmd has had no change since 2016, but the plugin format of Morrowind does not
change. mwpipe already controls the known risks:

- It does not clean plugins with OpenMW Lua records (`LUAL`), because tes3cmd cannot read them.
- It cleans only `.esp` plugins in the mod folders, not the base game or `.esm` files.
- It keeps the original plugins in `uncleaned-originals`.

A rare risk stays: tes3cmd can remove a copy of a record that the author put in the plugin on purpose.

## Decision

1. Keep the `clean` step and `--clean`. Do not deprecate them.
2. Keep the default `--delta-skip Cell,Dialogue,DialogueInfo`. It is the same as the default of delta_plugin.

## Consequences

- Only `clean` removes the dirty cell and dialogue records. Without `--clean`, these records stay in effect.
- mwpipe keeps tes3cmd and Perl in the image.
- If a later delta_plugin version merges cells and dialogue safely by default, write a new record that
  supersedes this one, and look at the default of `--delta-skip` and at `clean` again.
- A user who sees a problem after a clean can use the original plugin from `uncleaned-originals`.
