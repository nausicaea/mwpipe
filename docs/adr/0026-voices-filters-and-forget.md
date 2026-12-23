# ADR-0026: Use the same filters for voices generate, preview, normalize and forget

- Status: Accepted
- Date: 2026-12-23

## Context

[ADR-0017](0017-voices-improvements-from-mvg.md) left two items open
([issue 111](https://github.com/nausicaea/mwpipe/issues/111)): the command `voices forget`, and more filters for the
scope of a run. Both must use the same filters.

These facts are important for the decision:

- The TTS time is the largest cost of the voices step. It is better to keep too many files in the cache than too few.
- The name of a cache file is a hash of the model, the voice, the text and the language. It does not show the speaker or
  the source. Files with the same voice and text share one cache file.
- `voices generate` removes a file from `GeneratedVoices/` if the file has no audio in the cache.
- `voices generate` copies a file only if its cache key in the manifest changes. New audio for the same text and voice
  has the same key.
- `plugins` in `[lines]` selects the sources, but it also removes the files of the other sources from
  `GeneratedVoices/`.
- `voices normalize` replaces the audio in the cache and in `GeneratedVoices/`, and keeps no old copy. With ADR-0025, it
  also removes sounds, and the rule can remove a real word. Only a new request to the TTS server brings the word back.

## Options

For the syntax:

1. A flag for each filter.
2. One expression, for example `--filter 'race = "nord" and sex = "m"'`.

For the installed files (the files in `GeneratedVoices/`), when `voices forget` removes their audio from the cache:

1. Always remove them.
2. Keep them, and remove them only with a flag.

## Decision

### The filters

We use a flag for each filter. An expression needs a parser, and no known task needs one.

| Flag | It selects |
| --- | --- |
| `--race <race ID>` | The files for speakers of this race, also the files of single characters. |
| `--sex <m or f>` | The files for speakers of this sex, also the files of single characters. |
| `--actor <actor ID>` | The files that only this NPC or creature uses, as `voices preview` does now. |
| `--line <info ID>` | All files of this dialogue line. |
| `--plugin <file name>` | The files of this source: the plugin that adds the line first (ADR-0014). |

- The user can repeat a flag. The same flag two times means OR. Different flags mean AND.
- Upper and lower case are the same.
- The filters select from the lines that `[lines]` of `voices.toml` selects.
- The command stops if the load order does not have a value, or if the filters select no file. The message gives the
  reason.
- `voices generate`, `voices preview`, `voices normalize` and `voices forget` have these flags. `voices preview` needs
  at least one.
  `voices export` has none: it always moves the complete set.
- There is no filter for the text length or for unique lines. No known task needs them.

### `voices generate` with a filter

- The command makes only the audio of the selected files. The estimate is also only for these files.
- `limit` in `[lines]` applies after the filter.
- The command removes no installed file outside the filter. Its manifest entry stays too.

### `voices normalize` with a filter

- Without a filter, the command changes the complete cache, as before. It does not read the load order.
- With a filter, it changes only the audio of the selected files. It then needs the installed collection and
  `voices.toml`.
- If files outside the filter use the same audio, the report gives their number. The command asks for no confirmation,
  because these files need the same correction.
- The command writes a report of the changed files on stdout (ADR-0020), also with `--dry-run`: the speaker, the text
  and the removed time. Without a filter, the report has the cache keys, not the speakers and the texts.

### `voices forget`

`voices forget` removes the audio of the selected files from the cache. The next `voices generate` makes it again. The
command needs at least one filter, or `--unused`.

- **The installed files stay by default.** The game plays the old audio until the new audio is ready.
  `--uninstall` also removes the selected files from `GeneratedVoices/` and from the manifest.
- **An empty cache key in the manifest marks an installed file whose audio is forgotten.** `voices generate` keeps such
  a file while the plan has it and the cache has no audio for it. When the cache has audio again, the command replaces
  the file. `voices forget` writes the marks before it removes the audio, thus an interruption loses no mark.
- **Shared audio needs a confirmation.** If files outside the filter use the same audio, the command gives a warning
  with their number and asks the user. `--yes` gives the confirmation in advance. Without a terminal and without
  `--yes`, the command stops and removes nothing.
- `--uninstall` removes no file outside the filter. Such a file gets the mark if its audio is forgotten.
- `voices export` gives a warning with the number of marked files, because it cannot export their audio.

Before it removes files, the command writes a report on stdout (ADR-0020): the selected files, the number of cache
files, and the estimated time to make them again. With `--dry-run`, it writes the report, asks nothing and removes
nothing.

### `voices forget --unused`

`--unused` removes the cache files that the current `voices.toml` and load order do not use. The hash does not show why
a file is not used: a different voice, a changed text and a removed mod look the same. Thus this flag keeps a file in
all cases of doubt:

- It keeps the audio for all sources, for all line types, and with or without the ranks of the player. Thus the values
  in `[lines]` do not make a file unused.
- It keeps the audio of each file in the manifest.
- It stops if a plugin or an archive of `openmw.cfg` is missing, or if a voice is missing. The plan is then not
  complete.
- It always shows the number and the size of the files, and asks for a confirmation, as for shared audio.
- It touches only files with the name of a cache file.

It cannot be used with a filter or with `--uninstall`, because an unused file has no speaker and is not installed.

## Consequences

- Good: The user learns one set of flags. `voices preview --line` and `voices preview --actor` work as before.
- Good: A filter makes one part of the voices first, and does not remove the other voices from the game.
- Good: The user can test `voices normalize` on one voice, and listen to the changed lines, before it changes all files.
- Good: A character is not silent between `voices forget` and `voices generate`, also if `limit` stops the run early.
- Bad: The old audio stays in the game until the user starts `voices generate`. A user who wants silence must use
  `--uninstall`.
- Bad: `--actor` does not select the lines that a character shares with its race and sex. Use `--race` and `--sex`, or
  `--line`.
- Bad: The manifest gets a new value. An older mwpipe version does not know the mark, and removes such a file if the
  cache has no audio for it.
- Bad: `--unused` removes the audio of a mod that the user removed for a short time, and of a voice that the user wants
  to use again. The confirmation is the only protection.
- Bad: `--unused` leaves some unused files in the cache.
- Open: mwpipe sends no seed to the TTS server. If a server always uses the same seed, it makes the same audio again,
  and `voices forget` does not help. Test this with audio.cpp and LocalAI before the implementation of `voices forget`.
