# Research note: the results of the spike of ADR-0017

Status: research only. Date: 2026-12-20. This note gives the results of the spike of
[ADR-0017](../adr/0017-voices-improvements-from-mvg.md) (issue #100). The code of the spike is not merged. The
times of the scan are in [An index for the scan of the voices step](voices-scan-index.md#measurements).

The spike ran on the load order of the maintainer: 53 plugins, with Tamriel Rebuilt, Project Cyrodiil and
Skyrim: Home of the Nords. The load order has 20,231 lines with jobs (107,391 files).

## The transcripts of the reference clips

### Question

The reference clip of the voice `original` has the text of the records (`cloning::find_clips`). Is this text
the same as the words of the clip? If not, mwpipe must transcribe the clips.

### Method

1. The step wrote a sample of 300 voiced lines that a reference clip can use. The sample is the lines with the
   lowest SHA-256 of their sound path, thus it is the same on each run. The files come from the data
   directories and the BSAs, not from `GeneratedVoices/`.
2. LocalAI transcribed each file with whisper.cpp and the model `ggml-large-v3-turbo.bin` (Hugging Face commit
   `5359861c`, SHA-256 `1fc70f77…`), temperature 0, language `en`.
3. The spike compared the words (lower case, no punctuation) and calculated the word error rate (WER).

The backend was the gallery entry `cuda12-whisper` of LocalAI (image
`local-ai-backends:latest-gpu-nvidia-cuda-12-whisper`, digest `sha256:2641c5d9…`), not the pinned image of
the spike. The pod refused the pinned image because of `LOCALAI_REQUIRE_BACKEND_INTEGRITY`.

### Results

| Result | Lines |
| --- | --- |
| The same words (WER 0 %) | 258 (86 %) |
| A small difference (WER more than 0 % and 25 % or less) | 33 (11 %) |
| A large difference (WER more than 25 %) | 9 (3 %) |

The mean WER is 3.1 %. The 9 lines with a large difference have these causes:

| Cause | Lines | Example: the text, then the transcript |
| --- | --- | --- |
| Whisper writes a compound word as two words. | 2 | "smoothskin" → "smooth skin", "warmblood" → "warm blood" |
| Whisper does not know a name of the game. | 3 | "Almas Thirr" → "Almastir", "Hlaalu" → "Lalu", "Redguard" → "Red God" |
| Whisper hears a different word. | 2 | "You grow weak" → "He'll grow weak", "slows the feet" → "slows defeat" |
| The clip has a different text. | 2 | "Not now, Nord." → "Oh, not now, Nord." (`vo/ay/m/hlo_ay004.mp3`); "BEGIN OLD EBONHEART HELLOS" → "Emperor, king, and justice, citizen." (`vo/i/m/thlo_im003.mp3`) |

### Finding

Only 2 of 300 lines (0.7 %) have a text that is not the same as the clip. One of them has only one more word.
The other is a marker of a plugin ("BEGIN OLD EBONHEART HELLOS"), not a line. Most differences come from
whisper, not from the records. A transcription would mark correct lines with names of the game as bad.

Thus a transcription of the reference clips is not necessary. The marker is a line of the actor "dialog
placeholder". The sample has 8 lines of this actor: 6 have the same words, 1 has a whisper error, and 1 is the
marker.

A second run counted all clips whose text has no lower-case letter: 1 of 4,903 clips, the same marker
(`vo/i/m/thlo_im003.mp3`). Thus a rule that removes such clips is not necessary.

## The text rules of ADR-0018

### Method

The spike counted the lines (info IDs) of the jobs that each rule of ADR-0018 changes. The text is the text of
the plugin. "No setting" means that the rule changes the text without a value in `voices.toml`. A second run
with `-v` logged each line, and the examples below come from that log.

### Results

| Rule | Lines |
| --- | --- |
| Stage direction `[...]` | 205 |
| Stage direction `*...*` | 56 |
| Stage direction `<...>` | 7 |
| Stage direction `(...)` and `{...}` | 0 |
| No letter after the removal of the stage directions (no file) | 131 |
| `%PCName` as a form of address ("Greetings, %PCName.") | 2,634 |
| `%PCName` in a sentence | 420 |
| `%Global` (a macro that names one of the 1,631 GLOB records, and that is not a macro of the game) | 8 |
| The correction of "a" and "an" | 6 |
| Changed with no setting (the stage directions and "a" and "an") | 272 lines, 890 files |

The spike counted 842 lines for `%Global`. That count was not correct: the game has GLOB records with the
names of its macros (for example `PCRace`). 834 of the 842 lines have only macros of the game. The table gives
the 8 lines with a different macro. All 8 use `%CrimeGoldTurnIn`.

### Finding

- The form of address of `%PCName` has the most value: 2,634 lines. Now, the step removes the name. This
  sometimes gives an incorrect sentence: "You, %PCName, are the new chieftain of Thirsk!" → "You, are the new
  chieftain of Thirsk!". A form of address ("You, friend, are …") corrects this.
- `%Global` changes only 8 lines (`%CrimeGoldTurnIn`), and `[macros]` of the example `voices.toml` gives this
  macro a value already. Thus ADR-0018 has no rule for `%Global` now.
- The stage directions change a maximum of 268 lines (a line with two types of bracket is in two rows). The
  examples show that the rule is correct for most lines:
  - `[...]` alone is a description, not speech: "[The slave is too frightened to talk to you.]", "[Karrod says
    nothing.]". These lines get no file, which is correct. In a line, `[...]` is an action ("[Chuckles.]",
    "[whispers]") or a note of the game ("[This path to your destiny is broken …]").
  - One example has words inside the brackets: "[Whispers: Spoil-sport.]". The rule removes "Spoil-sport".
  - `*...*` is a sound: "*hic*", "*Hiccup*", "*sob*". Without the rule, the TTS service reads these words.
  - `<...>` is the full text of the 7 lines of one character who speaks with signs ("it's easier to sign").
    These lines get no file, which is correct.
- The correction of "a" and "an" changes only 6 lines, but each is an error now: "a outlander", "a Argonian".
- The first run after the update makes 890 files again (0.8 % of 107,391 files). This cost is small.

## The MP3 encoder of ADR-0019

### Method

`voices normalize --dry-run` of the spike wrote a blind listening test: 20 pairs of a cache file of the server
and its LAME encoding at the same level. The LAME file is a second encoding of the MP3 file of the server. A
new line has only one encoding (WAV to LAME), thus the test shows the worst case.

### Results

- The listening test (the maintainer, with headphones): no difference in 18 pairs, LAME sounds better in 2
  pairs, the server sounds better in 0 pairs. The second encoding with LAME causes no loss that a listener
  hears.
- `voices normalize --dry-run`: 36,098 of 46,695 files in the cache (77 %) need a new gain. 10,597 files have a
  peak that is less than 0.5 dB from −1 dBFS.

### Finding

LAME is a correct encoder for `voices normalize` and for the TTS output. The test gives no reason to keep the
MP3 files of the server or to use a higher bit rate.
