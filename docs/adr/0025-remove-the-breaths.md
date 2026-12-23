# ADR-0025: Remove the breaths before the speech from the generated lines

- Status: Proposed
- Date: 2026-12-23

## Context

With OmniVoice on audio.cpp (ADR-0023), generated lines have a muttering that is not in the text: the breath of the model
before it speaks. We measured 11 lines of the voice `wood elf/m`:

- 9 lines have it at the start.
- The line of 34 s also has it two times inside. audio.cpp divides a text of more than 30 s into parts and makes each part
  separately. The breath comes at the start of a part.
- It has 0.09 to 0.20 s and is 25 to 39 dB quieter than the loudest part of the line. There are 0.15 to 0.21 s of silence
  before it, and 0.20 to 0.54 s after it.
- The lines have no other separate, short sound that is more than 10 dB quieter than the loudest part.

We also measured 172 lines of the voice `imperial/m`. A rule that uses only the length, the level and the pauses changed 13
of them, and 8 of these sounds were not breaths. An example is the quiet end of a word before a pause: the "s" of "drakes".
Such a sound has quiet noise before it. A breath inside a line has exact silence before it, because audio.cpp puts 0.1 s of
exact silence between two parts.

audio.cpp removes only the silence before the first sound above −50 dBFS, thus the breath stays. We do not know why the
model makes it. `omnivoice.cpp`, the engine of LocalAI, has the same default settings and prepares the clip in the same way.

## Options

1. **Remove the breath in mwpipe**, with a rule for its length, its level and the pauses.
2. **Find the cause in audio.cpp** and wait for a corrected version.
3. **Use a different engine.** ADR-0023 selects audio.cpp.

## Decision

We use option 1. Option 2 stays possible: with a corrected engine, the rule finds nothing.

- A sound is a breath if it has at most 0.3 s, if each part of it is at least 20 dB quieter than the loudest part of the
  line, and if silence (below −60 dBFS) of 0.1 s comes before it and of 0.15 s after it.
- At the start of the line, mwpipe removes the breath and its silence. 0.1 s of the silence stays. Inside the line, the
  breath becomes silence, thus the time between the sentences stays. The last sound of a line always stays.
- Inside the line, a sound is a breath only if exact silence (samples of 0) of 0.04 s comes before it. The MP3 encoding makes
  the 0.1 s of audio.cpp shorter.
- The rule applies to all models and servers. It has no setting.
- The log shows the number of the changed texts, and with `--verbose` each text.
- `voices normalize` applies the same rule to the files in the cache. The cache key does not change.

## Consequences

- Good: The files are correct without new work of the TTS server.
- Bad: The rule can remove a real word that is very quiet and has a pause before and after it. The audio of the server is
  not in the cache, thus only a new request brings the word back.
- Bad: Inside a line, the rule finds only the breaths of a server that puts exact silence between the parts.
- Bad: The rule does not find a breath that is louder, that touches the speech, or that has background noise near it.
