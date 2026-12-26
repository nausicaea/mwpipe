# ADR-0030: Use CMU symbols for exact sounds in the pronunciation dictionary

- Status: Accepted
- Date: 2026-12-26

## Context

ADR-0018 permits only plain English spellings in `[pronunciation]`, because no model of the guide was known to read
phonetic symbols. But [OmniVoice](https://github.com/k2-fsa/OmniVoice#readme) reads the symbols of the CMU Pronouncing
Dictionary in brackets. The step removes stage directions before it applies the dictionary, thus these brackets go to the
server.

We tested audio.cpp 0.9.9 and the pinned model on a CPU, with one voice and one seed. A speech recognizer (Parakeet TDT 0.6B v3)
wrote the words. No person listened to the audio.

| Text | Words | Result |
| --- | --- | --- |
| CMU symbols with all stress digits | table, window, dragon, mountain, Balmora | All correct with 16 steps. With 8 steps, one line had added words |
| CMU symbols without the digits of unstressed vowels, or without all digits | table, dragon, mountain, Balmora | "Balmora" was incorrect |
| IPA | table, window | "table" was incorrect |

The symbols make the audio longer. audio.cpp calculates the length from the characters, and a digit counts as 3.5 letters.
Too much time can also add words. The field `speed` divides this length. We made these lines in one batch with the server (8
steps):

| Line | Plain text | CMU symbols | CMU symbols with `speed` |
| --- | --- | --- | --- |
| "Hail, Vivec." | 1.9 s | 2.6 s | 1.9 s |
| "The road to Balmora is long." | 2.9 s | | 2.9 s |

## Options

1. **Document the CMU symbols**, with or without a correction of the speed.
2. **Accept IPA in the dictionary**, and change it to CMU symbols. It has the same limit: only the sounds of American English.
3. **Use a model for IPA**, for example
   [omnivoice-ipa-onnx](https://huggingface.co/christopherthompson81/omnivoice-ipa-onnx). It needs a phonemizer for all lines and
   transcripts, and a model file that audio.cpp can read. We found no such file. The names of the game still need a dictionary.

## Decision

We use option 1, with a correction of the speed. It gives exact sounds without a new model, and a plain spelling stays the first
choice.

- mwpipe finds the symbols in the spoken text, and counts one letter for each sound. It calculates the length of the two texts
  as audio.cpp 0.9.9 does, also its rule for short lines. `speed` is the ratio of the two lengths.
- The rule for short lines needs the length of the reference clip and its words. Thus the correction is only for audio.cpp with
  `method = "inline"`, `voice_ref` and `reference_text`. Other servers get the same requests as before.
- mwpipe multiplies the `speed` of `[tts.fields]`, if the user set one.

## Consequences

- Good: The user can correct a name when no plain spelling is good.
- Good: Old dictionaries and the cache do not change. `speed` is not in the cache key. Lines with symbols that a user made before
  this version stay slower, until `voices forget` removes them.
- Bad: The calculation is a copy of the rule of audio.cpp. If a new version changes the rule, the speed becomes incorrect.
- Bad: With a different server, the lines with symbols are slower, and a different model can read the symbols as letters. mwpipe
  does not know the model, thus it gives no warning.
- Bad: Sounds that are not in American English have only a near symbol.
