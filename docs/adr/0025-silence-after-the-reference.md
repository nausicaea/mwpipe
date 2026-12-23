# ADR-0025: Add silence at the end of each reference clip

- Status: Accepted
- Date: 2026-12-23

## Context

With OmniVoice on audio.cpp (ADR-0023), many generated lines have a short muttering before the speech that is not in the text.
audio.cpp makes a text of more than 30 s in parts, and the muttering can come at the start of each part.

mwpipe joins the clips of the game to one reference clip. Many of these clips stop in the sound of the last word, thus the
reference had no silence at its end. audio.cpp gives the reference to the model directly before the new speech. We made the
same 11 lines of the voice `wood elf/m` with the old clip, and with the same clip and 0.3 s of silence at its end:

| | Old clip | With silence |
| --- | --- | --- |
| Lines with the muttering at the start | 10 of 11 | 0 of 11 |
| Muttering inside the line of 34 s | 2 | 0 |

Then we made the lines of two more voices with mwpipe, before and after this change:

| Files with a quiet sound of 0.2 s or more before the speech | Before | After |
| --- | --- | --- |
| Dagoth Ur (his clip has a constant background sound) | 19 of 38 | 2 of 38 |
| `imperial/m` | 1 of 172 | 0 of 172 |

The listening tests of the three voices agreed: the muttering was gone. All tests used OmniVoice on audio.cpp.

## Options

1. **Add silence at the end of the reference clip.**
2. **Remove the muttering from the generated files**, with a rule for its length, its level and the pauses. We made this rule
   and did not use it: the first version also removed quiet word ends, and it does not find a sound that touches the speech.
3. **Keep the clips as they are.** The user removes the muttering with a designed voice for each character.

## Decision

We use option 1, because it corrects the cause.

- mwpipe adds 0.3 s of silence at the end of each reference: automatic, hand-picked and designed. audio.cpp keeps 0.2 s of it.
- `reference_seconds`, `unique_min_seconds` and the limits of the length do not count this silence.
- There is no setting.

## Consequences

- Good: The generated lines need no correction.
- Bad: Each reference has a new hash. Thus mwpipe makes all lines of the cloned voices again, one time.
- Bad: We tested three voices, but only with OmniVoice on audio.cpp. We do not know the effect on other models (for example
  Qwen3-TTS) or on OmniVoice in LocalAI.
