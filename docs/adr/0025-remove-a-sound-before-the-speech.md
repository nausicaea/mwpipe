# ADR-0025: Remove a short, quiet sound before the speech of a generated line

- Status: Proposed
- Date: 2026-12-22

## Context

With OmniVoice on audio.cpp (ADR-0023), generated lines can start with a muttering that is not in the text. We measured
three lines of the voice `wood elf/m`:

| Sound | Its level | Level of the speech | Silence after it |
| --- | --- | --- | --- |
| 0.15 to 0.20 s | −43 to −33 dBFS | −15 to −13 dBFS | 0.33 to 0.54 s |

audio.cpp removes only the silence before the first sound above −50 dBFS, thus the muttering stays. The cause is not
known: `omnivoice.cpp`, the engine of LocalAI, has the same default settings and the same preparation of the clip.

## Options

1. **Remove the sound in mwpipe**, with a rule for its length, its level and the silence after it.
2. **Find the cause in audio.cpp** and wait for a corrected version.
3. **Use a different engine.** ADR-0023 and its measurements select audio.cpp.

## Decision

We use option 1. Option 2 stays possible: with a corrected engine, the rule finds nothing.

- The rule removes a sound at the start if it has at most 0.4 s, if each part of it is at least 15 dB quieter than the
  loudest part of the line, and if at least 0.2 s of silence (below −60 dBFS) comes after it. 0.1 s of the silence stays.
- The rule applies to all models and servers. It has no setting.
- The log shows the number of the changed texts, and with `--verbose` each text and the removed time.
- `voices normalize` applies the same rule to the files in the cache. The cache key does not change.

## Consequences

- Good: The files are correct without new work of the TTS server.
- Bad: The rule can remove a real first word that is very quiet and has a pause after it. The audio of the server is not in
  the cache, thus only a new request brings the word back.
- Bad: The rule does not find a muttering that is louder, or that has background noise after it.
