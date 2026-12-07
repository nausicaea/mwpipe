# ADR 0007: Deprecate `--clean` (tes3cmd)

## Status

Accepted. Date: 2026-12-07.

## Context

The optional `clean` step (`--clean`) runs `tes3cmd clean` on all `.esp` plugins of the collection.
`tes3cmd clean` removes these dirty records:

1. records that are the same as in their masters;
2. "evil GMSTs": game settings with their default values, which the Construction Set adds to a plugin when
   Tribunal or Bloodmoon is loaded;
3. junk cells, and object instances that are the same as in the masters.

These facts are important:

- The `delta` step (delta_plugin merge) already removes the records of item 1 in the merged plugin. It keeps
  the evil GMSTs.
- By default, the `delta` step does not merge cells (`--delta-skip Cell,Dialogue,DialogueInfo`). Thus it does
  not clean the records of item 3.
- An evil GMST sets a game setting to its default value. It is a problem only if a plugin that loads earlier
  changes the same setting on purpose. Then the evil GMST resets the change. The effect is a different game
  balance, not a crash.
- OpenMW finds an object instance by its reference number. An instance that is the same as in the master
  replaces the instance of the master. It does not make a second object. A junk cell can reset the cell data
  (for example, the name or the fog) that an earlier plugin changed.
- tes3cmd has had no change since 2016. It cannot read the OpenMW Lua records (`LUAL`), so mwpipe does not
  clean the plugins that have them. mwpipe needs a fake Morrowind install to run it, and Perl in the image.
- Modding-OpenMW.com does not clean all plugins. It cleans only the plugins that a list names, with
  arguments for each plugin.

## Decision

Deprecate `--clean` and the `clean` step. mwpipe writes a warning when the step runs. A later version
removes the step, the option and tes3cmd from the image.

The author of a collection or a mod list is responsible for clean plugins (see also
[ADR 0005](0005-no-dependency-resolution.md)).

## Consequences

- The evil GMSTs of a dirty plugin stay in effect. The effect is small, and the author of the list can
  replace the plugin.
- Junk cells of a dirty plugin stay in effect, because the `delta` step does not merge cells by default.
- A later version needs no tes3cmd and no Perl. The image becomes smaller, and one tool that nobody
  maintains goes away.
- Until the removal, a user can still use `--clean`.
