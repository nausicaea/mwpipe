# Cloned and designed voices

This page is a part of the [voices guide](voices-guide.md). It tells how to use the voices of the game (`original`), and
how to design a voice for a race that has none.

- [Original voices](#original-voices)
- [Races without voice files](#races-without-voice-files)
- [Designed voices](#designed-voices)

## Original voices

The voice `original` makes the new lines sound like the voice actors of the game. It is the `default` in the example
`voices.toml`. The TTS model must clone a voice from a reference clip, for example OmniVoice (`omnivoice` in the
[TTS server of `compose.yaml`](voices-guide.md#the-tts-server-of-composeyaml), `omnivoice-cpp-hq` in LocalAI) or Qwen3-TTS (`qwen3-tts-llamacpp`).

The step sends clips of the game voices to your TTS server only after you allow it: set `VOICE_CLONING_CONSENT=yes` in
`.env`. Set it only if you have the right to clone these voices. This is necessary also for designed voices.

You do not prepare voices on the server. mwpipe does these things:

1. It finds the voiced lines of the game: their sound files and their words. A line for a race and sex gives a clip of
   that voice. A line for one character gives a clip of that character.
2. It joins some of these clips into one WAV clip of about `reference_seconds`, with their words as the transcript. The
   greetings come first, because they have the normal speaking voice.
   It adds 0.3 s of silence at the end of each clip, also of the clips that you select or design. Without silence, OmniVoice
   can make a short muttering before the speech ([ADR-0025](adr/0025-silence-after-the-reference.md)).
3. It gives the clip to the TTS server.

### How the server gets the clip

`method` in `[cloning]` selects how:

- `localai` (the default if `voices.toml` has no `method`): a LocalAI voice profile (`POST /api/voice-profiles`). mwpipe makes a new profile only if the
  clip changes or the server lost it.
- `directory`: `<name>.wav` and `<name>.txt` in a folder that the server reads. `compose.yaml` mounts
  `TTS_REFERENCE_DIR` (default `./references`) at `/references`. Give your server the same folder.
- `inline` (in the example `voices.toml`): the clip in each speech request, in JSON fields that you set in
  `[cloning.fields]`. A field can be a text, a table or a list. The example has the fields of audio.cpp.

LocalAI gives a user who is not an administrator at most 20 profiles (and 100 MiB of clips). With more cloned voices than
`max_profiles` (default 20), the step makes the lines in groups of voices, and removes its profiles of the earlier
groups. Profiles that you made yourself also use the limit: if the step stops with HTTP 409, remove some of them, or set a
lower `max_profiles`. With the key of an administrator, set `max_profiles = 0` (no limit).

`voices purge-profiles` removes **all** profiles that the key of mwpipe can see on the servers, also the profiles that
you made yourself. The next run makes the profiles of mwpipe again:

```sh
./mwpipe.sh --dry-run voices purge-profiles   # count the profiles
./mwpipe.sh voices purge-profiles
```

### Characters with a voice of their own

With `unique_actors = true` (the default), each character with voice files of its own (for example Vivec or Almalexia)
gets its own voice. A clone of a short clip is weak: a character with less than `unique_min_seconds` (default 6) of usable
voice files keeps the voice of its race and sex. An entry in `[actors]` replaces that voice; `"original"` there has no
minimum.

Some characters have more than one actor ID, for example `svenja snow-song` and `svenja_outside`. NPCs with voice files
and the same name, race and sex share one voice, and mwpipe makes each of their texts one time.

### The length of the clip

The default of `reference_seconds` is 6. A longer clip can sound a little better, but each line takes more time: in a
test, 13.5 seconds took approximately 1.2 seconds more for each line. In blind tests, 20 seconds did not sound better than
12 seconds. For the tests, see [the design](design/voices.md#the-voice-original).

A different clip makes all lines of that voice again. A different `method` does not.

### Select the clips yourself

In blind tests, the automatic clip was usually the best. If a voice sounds wrong to you, select its lines yourself in
`[cloning.references]`: the name of the reference ("race/sex", or the actor ID of a character) and the sound files of
voiced lines of the game, relative to `Sound`. For example, these lines gave a rougher Dark Elf voice and a more
Khajiit-like voice, in a listening test that was not blind:

```toml
[cloning.references]
"dark elf/m" = ['Vo\d\m\Hlo_DM043.mp3', 'Vo\d\m\Hlo_DM076.mp3', 'Vo\d\m\Srv_DM030.mp3']
"khajiit/m" = ['Vo\k\m\Hlo_KM017.mp3', 'Vo\k\m\Hlo_KM027.mp3', 'Vo\k\m\Hlo_KM011.mp3']
```

Use single quotes for paths with `\`, or write them with `/`. A file can be a line of any voice of the load
order, loose or in a BSA. mwpipe takes the words of each line from the game, and uses the files in the given
order. `reference_seconds` does not apply; the clip can have at most 60 seconds. A character in
`[cloning.references]` gets its own voice also if its clip is shorter than `unique_min_seconds`. The step stops
if a file is not a usable voiced line (a greeting, a topic or a `Say` in a script, with 3 or more words and no
text macros), or if the files give less than 3 seconds of audio. A new clip makes the lines of that voice again.

### Voices that only scripts play

mwpipe does not use the lines that a script plays from the player (`Player->Say`) for the automatic clips, because it cannot
know who speaks. An example is Dagoth Ur. Select these files yourself:

```toml
[cloning.references]
"dagoth_ur_1" = ['Vo\Misc\Dagoth Ur Welcome A.mp3']
"dagoth_ur_2" = ['Vo\Misc\Dagoth Ur Welcome A.mp3']
```

If the script names a `.wav` file but the game has an `.mp3` file, write the name with `.mp3`.

## Races without voice files

A race from a mod often has no voice files. The step then stops and names the race. You have these options:

- a voice of your server in `[voices]`
- clips of a different race in `[cloning.references]`
- a [designed voice](#designed-voices)
- `skip`: make no files. For example, for two races of Tamriel Rebuilt:

  ```toml
  [voices]
  default = "original"
  "t_val_imga" = "skip"        # both sexes
  "t_els_ohmes/f" = "skip"     # only the women
  ```

The log gives the number of skipped files for each race and sex. A character of a skipped race that has a voice of its
own still gets its files.

## Designed voices

A race from a mod (for example the Imga or the Ohmes of Tamriel Rebuilt) often has no voice files. You can
design a voice for it with a TTS model that makes a voice from a description. mwpipe then clones that voice,
as it clones the voices of the game. A designed voice can also replace the voice of a race and sex or of a
character that has voice files.

1. Install one or more voice-design models in LocalAI. `scripts/import-voicedesign-models.py` downloads
   Qwen3-TTS VoiceDesign (and on request Maya1, MOSS-VoiceGenerator and FireRedTTS3-Instruct) and writes their
   LocalAI configuration. Qwen3-TTS VoiceDesign gave the most reliable voices in tests. The page selects it
   first. Run `scripts/import-voicedesign-models.py --help` for the options.

   ```sh
   scripts/import-voicedesign-models.py --models-dir ~/.localai/models
   ```

2. Run the voices step. If a race has no voice, the step stops and names the voices that are missing, for
   example `t_val_imga/m (original): 120 files, ...`.
3. Open `scripts/voice-designer.html` in a browser, and connect it to LocalAI. LocalAI must accept requests
   from the page (CORS). Paste the error of step 2 into "Missing voices": the page lists each voice.
4. For each voice: write a description, generate samples, and select the best sample. Then export it. The
   page writes `<name>.wav` (the sample) and `<name>.txt` (the sample text) into the folder that you select
   (Chrome and Edge), or downloads them. `<name>` is the voice name in lower case, with `-` for each
   character that is not a letter, a digit or `_`: `t_val_imga-m.wav` for `t_val_imga/m`. The page
   asks you before it exports a sample that you made for a different voice. It does not export a voice if a different
   voice of the list has the same file name.
5. Put the files in `./designed-voices` next to `mwpipe.sh` (set `DESIGNED_VOICES_DIR` in `.env` for a
   different folder), and run the voices step again.

The example `voices.toml` sets `designed_dir = "/designed-voices"` in `[cloning]`. If your `voices.toml` is
older, add this line. A designed voice needs the voice `original` for its race and sex (for example
`default = "original"`), or for the character in `[actors]`. The clip must have 3 to 60 seconds. The step stops
if a file name is not a race and sex or an actor ID of the load order, if the `.txt` file is missing, or if
`[cloning.references]` also has the same voice. A new clip makes the lines of that voice again.

### Tips for the voice designer

- **MOSS-VoiceGenerator:** keep the sample text shorter than 200 characters. MOSS makes a longer text in parts, and each
  part gets a different voice.
- **FireRedTTS3:** the language must agree with the sample text. A wrong language breaks the speech. "Automatic" finds
  the language from the script of the text. For a text in Latin letters (other than English or Vietnamese), select the
  language.
- **Maya1:** it speaks only English.
- **An accent:** write the sample text in the language of the accent (for example Russian), and write the description
  without the accent. The voice-design models do not apply an accent from the description. mwpipe clones the voice for
  the English lines, and the clone keeps some of the accent.
- **A creature:** the voice-design models make only human voices. Select an effect in step 4 of the page (for example
  golem, dragon or zombie). Low effects survive cloning best. Effects that change in time (feline, serpent, automaton)
  survive less.
- **Listen to the clone:** save a profile, and use "Test" with the clone model of mwpipe before you run the voices step.
  The page saves the profile without a language, as mwpipe does. "Test" sends no language: if you set
  [`language`](voices-guide.md#language) in `voices.toml`, the lines of mwpipe can sound different.

The page removes the silence at the start and at the end of each sample. It refuses an answer of the server that is not
a WAV file, that is damaged, or that contains only silence. It waits at most 10 minutes for a sample.
