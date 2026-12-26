# ADR-0029: Add the flags --keyword and --limit to the voices commands

- Status: Proposed
- Date: 2026-12-26

## Context

A user who changes `[pronunciation]` in `voices.toml` wants to listen to the result. The filters of
[ADR-0026](0026-voices-filters-and-forget.md) cannot select the lines that have a word, for example "Hla Oad". The user
must find the info IDs of these lines and give each one with `--line`.

A word can also be in many lines, and each line can have a file for each race and sex. `limit` in `[lines]` keeps such a
test small, but it applies to all runs. The user must change `voices.toml` before and after the test.

These facts are important for the decision:

- mwpipe prepares the text of a line in this order: the text overrides, the text macros, the pronunciation.
- The value of a macro can be different for each speaker of the same line.
- A new spelling changes the cache key. Thus a test of a spelling does not need `voices forget`.
- mwpipe ignores an unknown key in `[lines]`, and gives no message.
- The example `voices.toml` has `limit = 100`. It keeps the first run of a new user small.

## Options

For the text that the keyword filter searches:

1. The text of the load order, before the text overrides, the text macros and the pronunciation.
2. The text after the text overrides, but before the other rules.
3. The spoken text, after all rules.

For the match:

1. The rules of `[pronunciation]`: whole words, with any case and white space.
2. A part of a word, or a regular expression.

For the limit:

1. A flag that overrides `limit` in `[lines]` for one run.
2. A flag that replaces `limit` in `[lines]`.

## Decision

### `--keyword <words>`

The filter selects the files of the lines whose text has these words. `voices generate`, `voices preview` and
`voices forget` have it. The rules of ADR-0026 for the filters apply to it.

- **It searches the text of the load order (option 1): the text of the game, with the changes of the mods.** Thus the
  same keyword works before and after a change of a spelling or a text override in `voices.toml`.
- **It uses the pattern of `[pronunciation]` (option 1).** Thus it finds the same words as an entry of the dictionary.
- The command stops if one of the keywords is in no line for which the step makes a file.

### `--limit <number>`

The flag overrides `limit` in `[lines]` for one run (option 1). `--limit 0` means no limit. Without the flag, the value
in `voices.toml` applies.

- `voices generate` and `voices preview` have the flag. `voices forget` does not have it, because it makes no audio.
- The flag is not a filter. `voices preview` still needs at least one filter, and the limit applies after the filters.

We do not replace the setting. An old `voices.toml` with `limit = 100` would then have no effect, without a message. The
run would make all files, possibly on a rented server.

## Consequences

- Good: One command makes a small test of a spelling, and `voices.toml` does not change for it.
- Good: The dictionary and the filter use one pattern, thus they cannot become different.
- Good: Old `voices.toml` files work as before.
- Bad: The filter does not find words that come from a text macro, for example the name of the speaker.
- Bad: The filter does not find words that are only in a text override. Use `--line` for such a line.
- Bad: The filter does not find a part of a word. The user must give each form of the word.
- Bad: The limit has two places. The messages about the limit name both.
