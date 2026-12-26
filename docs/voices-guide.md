# Voices guide

The command `voices` makes voice files for the dialogue lines that have none. Kezyma's
[Voices of Vvardenfell](https://www.nexusmods.com/morrowind/mods/52279) (VoV) plays them.
mwpipe distributes no audio and no voices: your own TTS server makes the files.

| I want to | Read |
| --- | --- |
| Make voices the first time | [Requirements](#requirements), [Procedure: make the first voices](#procedure-make-the-first-voices) |
| Listen to some lines or one character | [Listen to some files](#listen-to-some-files) |
| Make one race, character or line in one run | [Filters](#filters) |
| Make some audio again | [Make audio again](#make-audio-again) |
| Make fewer or other lines in all runs | [Select the lines](#select-the-lines) |
| Correct the words or the pronunciation | [Change the spoken text](#change-the-spoken-text) |
| Start a TTS server | [The TTS server of `compose.yaml`](#the-tts-server-of-composeyaml) |
| Know the time and the cost before a long run | [Estimate the time and the cost](#estimate-the-time-and-the-cost) |
| Use the voices of the game, or design a voice | [Cloned and designed voices](voices-cloning.md) |
| Use more computers or a rented GPU | [More TTS servers](#more-tts-servers), [A TTS server on a rented GPU](voices-rented-gpu.md) |
| Make the voices on one computer and play on another | [Move the voices to another computer](#move-the-voices-to-another-computer) |
| Update from an old mwpipe version | [Notes for updates](#notes-for-updates) |

The comments in [`config/voices.toml`](../config/voices.toml) explain each setting. This guide does not repeat all of
them. For the design of the step, see [docs/design/voices.md](design/voices.md).

## Requirements

- OpenMW 0.51 or later.
- An installed collection with VoV (with `Voices of Vvardenfell.omwscripts` in the load order).
- A TTS server with the OpenAI-compatible endpoint `POST /v1/audio/speech` that can send WAV or MP3, for example
  LocalAI, TTS-WebUI, Kokoro-FastAPI or OpenVINO Model Server. `compose.yaml` has [one that you can
  use](#the-tts-server-of-composeyaml).
- For the voice `original` (the cloned voices of the game): a model that can clone a voice, and
  `VOICE_CLONING_CONSENT=yes` in `.env`. See [Cloned and designed voices](voices-cloning.md).

## Procedure: make the first voices

1. Start the [TTS server of `compose.yaml`](#the-tts-server-of-composeyaml), or
   [a different server](#use-a-different-tts-server).
2. If you use a different server, set `endpoint`, `model` and `method` in `config/voices.toml`.
3. If the server needs a key, put it in `secrets/tts_api_key`. Do not put the key in `voices.toml`.
4. Set the voices in `[voices]`: a voice for each race and sex, or a `default`. A voice is `original`, `skip` (no
   files), or the name of a voice of your server.
5. Count the lines and the files. This makes no audio:

   ```sh
   ./mwpipe.sh --dry-run voices
   ```

6. Listen to one character:

   ```sh
   ./mwpipe.sh voices preview --actor fargoth
   ```

7. Make a small number of files. The example `voices.toml` has `limit = 100` in `[lines]` for this:

   ```sh
   ./mwpipe.sh voices --progress
   ```

8. Examine the [estimate](#estimate-the-time-and-the-cost) of the time. Then set `limit = 0`, and make all files in the
   background:

   ```sh
   ./mwpipe.sh --detach voices
   ```

A run can take many hours: a complete Morrowind collection has more than 50,000 texts. You can stop a run at all
times. The step keeps the audio in the cache, thus the next run continues and sends only new or changed lines.

Do not use `docker compose run -d` for a run in the background: compose alone runs mwpipe as UID 1000, not as your
user, and then mwpipe cannot write the cache and the state.

## The TTS server of `compose.yaml`

`compose.yaml` has an optional TTS server: [audio.cpp](https://github.com/0xShug0/audio.cpp) with the model OmniVoice. The
example `voices.toml` uses it. The first start downloads the image and the model (1.6 GB).

| Service | Hardware | Image (download) |
| --- | --- | --- |
| `tts-cuda` | NVIDIA GPU, on Linux with the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/install-guide.html), or on Windows with Docker Desktop (WSL 2) | 2.9 GB |
| `tts-vulkan` | AMD or Intel GPU on Linux. Set `RENDER_GID` in `.env` (see `.env.example`) | 0.3 GB |
| `tts-cpu` | No GPU. It is very slow: use it only for a test | 0.3 GB |

**Licence:** The licence of the OmniVoice model is CC-BY-NC. It does not permit commercial use.

1. Start one service, and wait until it is ready:

   ```sh
   docker compose up -d --wait tts-cuda
   ```

2. If the service does not start, examine its log:

   ```sh
   docker compose logs tts-cuda
   ```

3. After the voices step, stop the service. This makes the memory of the GPU free:

   ```sh
   docker compose stop tts-cuda
   ```

### Options of the TTS server

The three services use flash attention, which makes each line faster
([ADR-0027](adr/0027-flash-attention-for-the-tts-server.md)). To give audio.cpp other options, set `command` in
`compose.override.yaml`. Its first word is the backend. This list replaces the list of `compose.yaml`. For example,
this file stops flash attention:

```yaml
services:
  tts-cuda:
    command: [cuda, --session-option, omnivoice.perf_mode=off]
```

Then start the service again with `docker compose up -d --wait tts-cuda`. The
[audio.cpp documentation](https://github.com/0xShug0/audio.cpp/blob/v0.9.9/docs/models/omnivoice.md#session-options-use-with---session-option)
lists the session options of OmniVoice.

mwpipe does not know these options. Thus a change does not make the files in the cache again.

### Docker on macOS

Docker on macOS cannot use the GPU. On a Mac, start a server outside Docker, for example LocalAI or the macOS release of
audio.cpp, and [use it as a different server](#use-a-different-tts-server).

### Use a different TTS server

- **Address:** For a server on the same computer, set `endpoint = "http://host.docker.internal:<port>/v1"`. In the
  container, `localhost` is the container itself. On Linux, the server must also accept connections from the Docker
  network, not only on `127.0.0.1`.
- **LocalAI:** Install the model with `local-ai models install omnivoice-cpp-hq`. Then set `model = "omnivoice-cpp-hq"`
  and `batch = 1` in `[tts]`, and `method = "localai"` in `[cloning]`. Add the [random seed](#the-seed).
- **audio.cpp outside Docker:** Start it with the options of [`docker/tts/start.sh`](../docker/tts/start.sh). Keep
  `model` and `[cloning]` of the example.
- **Other servers:** Set `batch = 1` in `[tts]`. See [How the server gets the clip](voices-cloning.md#how-the-server-gets-the-clip).

## Commands

| Command | Use |
| --- | --- |
| `voices` (`voices generate`) | Make the files. With [filters](#filters), make a part of them. |
| `voices preview` | [Listen to some files](#listen-to-some-files). |
| `voices forget` | [Make audio again](#make-audio-again), or [remove unused audio](#remove-unused-audio) from the cache. |
| `voices export`, `voices import` | [Move the voices to another computer](#move-the-voices-to-another-computer). |
| `voices normalize` | [Set the peak](#normalize-old-files) of the files of mwpipe 1.19 and earlier. |
| `voices purge-profiles` | [Remove the LocalAI voice profiles](voices-cloning.md#how-the-server-gets-the-clip). |

These options are useful with `voices`: `--dry-run` (make nothing), `--progress` (a progress bar, only on a terminal),
`--show-modifications` (show the [lines that mods changed](#the-lines-that-mods-changed)) and `--json`.

## What the step does

1. It reads the dialogue lines, NPCs and creatures of the load order.
2. It finds the speakers of each line. For each speaker, it finds the file that VoV plays. Files in BSAs count too,
   thus the step keeps the lines of voice packs such as Tamriel Rebuilt Voices. The step gives a warning about files in
   directories where VoV does not look, and ignores them.
3. It selects one file for each race and sex that has no file. An NPC in `[actors]` gets its own file. It also makes
   again the lines whose text a mod changed.
4. It asks the server for one line alone, then for one line of each voice. If the server rejects a voice, the step stops
   and shows the entries of `voices.toml` that use it.
5. It makes the other files, and writes them to `GeneratedVoices/<source>.voices/`. Each directory gets a `data=` entry
   at the end of `openmw.cfg`.

The **source** of a line is the plugin that adds it first, for example `Bloodmoon.esm`. A plugin that only changes a
line (for example Patch for Purists) does not change its source. To turn off the voices of one source, remove its
`data=` entry from `openmw.cfg`.

Each run calculates the complete set of files again. If a voice pack later supplies a line, the step removes its own
file. The step skips the types that VoV does not play (`voice`, `journal`) and the lines whose speaker it cannot find.
VoV writes `VoV: Missing Line at <path>` to `openmw.log` for each line that it cannot play.

## Filters

With filters, `voices generate`, `voices preview` and `voices forget` select only a part of the files:

| Filter | It selects |
| --- | --- |
| `--race <race ID>` | The files for speakers of this race, also the files of single characters. |
| `--sex <m or f>` | The files for speakers of this sex, also the files of single characters. |
| `--actor <actor ID>` | The files that only this NPC or creature uses: the lines with a condition for this character, and the files of its own voice (an entry in `[actors]`, or a character with a cloned voice of its own). |
| `--line <info ID>` | All files of this dialogue line. |
| `--plugin <file name>` | The files of this source: the [plugin that adds the line first](#what-the-step-does). |
| `--keyword <words>` | The files of the lines whose text has these words, for example `"Hla Oad"`. |

```sh
./mwpipe.sh voices generate --race "dark elf" --sex m            # the men of one race
./mwpipe.sh voices generate --race nord --race redguard          # two races
./mwpipe.sh --dry-run voices generate --plugin Bloodmoon.esm     # the time for one source
```

- The same flag two times means OR. Different flags mean AND. Upper and lower case are the same.
- `voices generate` does not change the files outside the filters: they stay in `GeneratedVoices/`. This is the
  difference from `plugins` in `[lines]`, which removes the files of the other sources.
- The filters select from the lines that [`[lines]`](#select-the-lines) selects. The [limit](#select-the-lines) applies after the filters.
- The report and the estimate give only the selected files. The counts of the lines are for all lines that `[lines]`
  selects, but `changed by mods` counts only the selected lines.
- Most lines of a character use the files of its race and sex. `--actor` does not select them: use `--race` and
  `--sex`, or `--line`.
- A creature has no race and no sex. Use `--actor`.
- `--keyword` finds the same words as an entry in [`[pronunciation]`](#pronunciation): only whole words match. It
  searches the text of the load order (the game and its mods), and not the texts of your `voices.toml`: the
  [text overrides](#text-overrides) and the spellings. It does not find words from a [text macro](#text-macros), for
  example the name of the speaker.
- The command stops if the load order does not have the race, the character, the line or the plugin. It also
  stops if no line has the keyword, or if the filters select no file.

## Listen to some files

Use `voices preview` to examine a voice or a text rule before a long run. The command needs at least one
[filter](#filters):

```sh
./mwpipe.sh --dry-run voices preview --line 1234567890   # show the texts, make no file
./mwpipe.sh voices preview --line 1234567890             # all files of the line with this info ID
./mwpipe.sh voices preview --actor fargoth               # the files that only this NPC or creature uses
```

Then open `voice-preview/index.html` in a browser. For each file, the page shows the speaker, the voice, the text
and an audio player. The page needs no web server.

- The command uses the same plan, text rules, servers and cache as the step. Thus it makes only the files that
  the step makes. For example, with `greetings_only = true` it makes only greetings, and it makes no file for a
  line that has a file of VoV. The command stops with an error if there is no file to make.
- The command does not write to `GeneratedVoices/`, and it does not change `openmw.cfg` or the manifest. The files
  stay in the cache, thus the next `voices generate` does not send them to the server again.
- The files go to `./voice-preview` next to `mwpipe.sh`. Set `VOICE_PREVIEW_DIR` in `.env` for a different folder.
- Each command replaces the page and the MP3 files of the folder. If the folder has files, but no page of
  `voices preview`, the command stops and removes nothing.
- The [limit](#select-the-lines) also applies. The page shows "no audio" for a file that the command did not make.

## Make audio again

The step makes each text only one time, and keeps the audio in the cache. If you do not like the audio of some files,
remove it from the cache with `voices forget` and at least one [filter](#filters). Then make it again:

```sh
./mwpipe.sh --dry-run voices forget --line 1234567890   # show the files, remove nothing
./mwpipe.sh voices forget --line 1234567890
./mwpipe.sh voices generate --line 1234567890
```

- **LocalAI:** Add the [random seed](#the-seed) first. Else the server makes the same audio again.
- The report shows the selected files, the number of audio files in the cache, and the estimated time to make them
  again.
- The files stay in `GeneratedVoices/`: the game plays the old audio until `voices generate` makes new audio. To remove
  the files from the game too, add `--uninstall`. This also works after `voices forget`.
- Files with the same voice and text use the same audio. If files outside the filters use it too, the command asks you
  first. `--yes` skips the question. Without a terminal (for example with `-d`, or if you send the report to a file),
  the command stops and removes nothing, unless you give `--yes`.
- `voices export` cannot export the removed audio. It gives a warning.

### Remove unused audio

A change of the voices, the texts or the load order leaves old audio in the cache. To remove it:

```sh
./mwpipe.sh voices forget --unused
```

The command shows the number and the size of the files, and always asks you before it removes them (or give `--yes`).

- **Examine the load order first.** mwpipe cannot see why audio is not used. The command also removes the audio of a mod
  that you removed for a short time, and of a voice that you want to use again.
- The values in `[lines]` do not matter: the audio of all sources and line types stays, with and without the ranks of
  the player. The audio of the files in `GeneratedVoices/` stays too.
- The command stops if a data directory, a plugin or an archive of `openmw.cfg` is missing, or if a voice is missing in
  `voices.toml`.
- You cannot use `--unused` with a filter or with `--uninstall`.

## Select the lines

These settings are in `[lines]` of `config/voices.toml`:

| Setting | Default | Example file | Effect |
| --- | --- | --- | --- |
| `greetings_only` | `true` | `false` | Make only the greetings. VoV's greetings-only mode needs no more. |
| `limit` | `0` (no limit) | `100` | The most texts that one run makes: one line of each voice first, then a sample from all parts of the load order. For one run, use `--limit`. |
| `plugins` | all sources | all sources | Make [the lines of some plugins](#make-the-lines-of-some-plugins-first) only. |
| `regenerate_changed` | `true` | `true` | Make again [the lines that mods changed](#the-lines-that-mods-changed). |
| `skip_macros` | `false` | a list | Skip the lines with [text macros](#text-macros) that have no value. |
| `player_ranks` | `false` | `false` | Make [a file for each rank of the player](#text-macros). |

`voices generate` and `voices preview` have the flag `--limit <number>`. It overrides `limit` for one run, and
`--limit 0` removes the limit:

```sh
./mwpipe.sh voices preview --keyword "Hla Oad" --limit 5
```

The default applies if `voices.toml` does not have the setting. To make no files for a race, set its voice to `skip`.
The example file does this for some races of mods that have no voice files.

### Make the lines of some plugins first

To make the lines of some sources only, in all runs, list their plugins in `plugins` in `[lines]`. For one run, use the
filter [`--plugin`](#filters). For example:

```toml
[lines]
plugins = ["Morrowind.esm", "Tribunal.esm", "Bloodmoon.esm"]
```

- The names are the file names of the plugins in `openmw.cfg`. Upper and lower case are the same.
- The step stops if a name is not the source of a dialogue line in the load order. A wrong name would select no
  lines.
- The estimate of a dry run gives only the listed sources. Use it with `scripts/voices-cost.py` to see the cost of
  these plugins.
- `GeneratedVoices/` then has only the files of the listed sources. The step removes the files of the other
  sources, but their audio stays in the cache: when you add a plugin to the list again, the step copies its files
  from the cache and does not send them to the server again.
- To make all sources, remove `plugins`, or add the other plugins to the list.

### The lines that mods changed

With `regenerate_changed = true` in `[lines]` (the default), the step makes again each line whose text is
different from the text in the base game (`Morrowind.esm`, `Tribunal.esm`, `Bloodmoon.esm`, and Patch for Purists if
it is in `content=`). The report of the counts gives the number of these lines (`changed by mods`). With
`--show-modifications`, the step also writes the report of each changed line: the info ID, the source, the old text
and the new text.

```text
voices: the lines whose text a mod changed. The step makes them again
info ID  source         old text  new text
2        Morrowind.esm  Bye.      Goodbye.
```

The source is not the mod that changes the line (see [What the step does](#what-the-step-does)). Use a dry run with
`--show-modifications` to examine the changes before the step makes the audio: `./mwpipe.sh --dry-run
--show-modifications voices`.

## Change the spoken text

The step changes the text of a line before it sends it to the server, in this order: the text overrides, the stage
directions and the text macros, then the pronunciation. The subtitles of the game do not change.

A change of these settings makes again only the lines whose spoken text changes. Do a dry run first to see the number of
texts, and use `voices preview` to listen to a change.

### Text overrides

To change the spoken text of one line, write it in `config/voices.toml`:

```toml
[overrides]
"[Whispers: Spoil-sport.]" = "Spoil-sport."   # say only the words of the speaker
"Zzzzz..." = ""                               # no file for this line
'He said "go", %PCName.' = "He said go."
```

- The key is the full text of the line as the plugin gives it, with `@`, `#` and the macros (`%PCName`). Upper and
  lower case are different. White space is not important: write a line break as one space.
- Use `'...'` for a text that has the character `"`.
- The override applies to all lines with this text, for all speakers.
- An empty value makes no file for the line. The report of the counts gives the number of these lines.
- An override does not replace a file of VoV or of a voice pack. The step makes a file only for a line that has no
  file, or whose text a mod changed.
- The step logs a warning for each override that matches no line of the load order, for example after a mod changed
  the text.

### Stage directions

Some lines have a text that is not speech, for example "[Chuckles.] Come in." or "I am *hic* fine.". The step removes
each span `(...)`, `[...]`, `*...*`, `<...>` and `{...}` with its text.

- A character without its partner stays ("Yes [he nods.").
- A line that then has no letter gets no file, for example "[The slave is too frightened to talk to you.]".
- This rule has no setting.

### Text macros

The text of a line can have macros, for example `%PCName` or `%Rank`. A voice file has fixed words, thus the step
replaces each macro:

- `%Name`, `%Race`, `%Class`, `%Faction`, `%Rank`: the names of the game, if the step knows them from the speaker (one
  character, the race of the file, or the conditions of the line).
- All other macros: the value in `[macros]` of `voices.toml`. Some macros have a default, for example "outlander" for
  `%PCRace`. If a macro has no value, the step removes it.

The log lists the macros that have no value, with the number of lines and an example line. Add a value to `[macros]` if
a sentence is not complete without them. To skip the texts where a macro has no value, list the macro in `skip_macros`,
for example `skip_macros = ["%Name", "%Class", "%Rank"]`. `skip_macros = true` skips all lines with macros. VoV then
shows only the text of these lines.

A line for all factions that names `%Faction` gets one file for each faction. With `player_ranks = true`, a line with
`%PCRank` or `%NextPCRank` (for example a promotion) gets one file for each rank of the player, with the correct rank
names. These are many files. Without it, the line gets one file, with the value of `[macros]`.

#### The name of the player

A voice file cannot say the name of the player (`%PCName`). Without a setting, the step removes the name and the
commas next to it. To give words for the name, set these values in `config/voices.toml`:

```toml
[macros]
"%PCName," = "friend"
"%PCName" = "you"
```

| Key | Use | Text | With the value | Without a value |
| --- | --- | --- | --- | --- |
| `"%PCName,"` | A comma is next to the name | "Greetings, %PCName." | "Greetings, friend." | "Greetings." |
| | | "You, %PCName, are late." | "You, friend, are late." | "You are late." |
| | | "Ah, %PCName, it is you." | "Ah, friend, it is you." | "Ah, it is you." |
| `"%PCName"` | All other names | "It is like %PCName helped me." | "It is like you helped me." | "It is like helped me." |

Without a value, one comma stays after an interjection ("Ah", "Yes") or a clause with "if", "when" or a similar word.

The step also corrects "a" and "an" before the value of each macro: "A %PCRace" becomes "An outlander". The first
letter of the value decides. A list of exceptions gives the correct article for words with a different sound ("a
union", "an honest man"). If the article is wrong for a different word, use a text override. This rule has no setting.

### Pronunciation

A TTS model can say the names of the game incorrectly. Give it a different spelling in `config/voices.toml`:

```toml
[pronunciation.global]             # all speakers
"Seyda Neen" = "Sayda Neen"

[pronunciation."dark elf/m"]       # one race and sex
"Seyda Neen" = "Sayda Nayn"
```

- An entry is a word or a group of words, and its spelling. The spelling is plain English text, or
  [CMU symbols](#cmu-symbols) for OmniVoice. It is not IPA. Do not use hyphens in a spelling, because a model can read a
  hyphen as a word break.
- Upper and lower case are the same. Only whole words match: `Vivec` matches in "Vivec's", but not in "Vivecs". A
  longer entry has priority ("Dagoth Ur" before "Dagoth"). The order of the entries is not important.
- The name of a table says who speaks. It has the same format as the keys of `[voices]` and `[actors]`, for cloned
  voices and for voices of your server:

  | Table | Speakers |
  | --- | --- |
  | `[pronunciation.global]` | All speakers |
  | `[pronunciation."dark elf"]` | A race, both sexes |
  | `[pronunciation."dark elf/m"]` | A race and sex |
  | `[pronunciation.creature]` | All creatures |
  | `[pronunciation.vivec_god]` | One actor (NPC or creature) |

- To listen to the result, use `voices preview` with the filter [`--keyword`](#filters). A new spelling makes new
  audio, thus `voices forget` is not necessary:

  ```sh
  ./mwpipe.sh voices preview --keyword "Seyda Neen" --race "dark elf" --sex m
  ```

- If more than one table has the same words, the most specific table applies: the actor, then the race and sex,
  then the race (or `creature`), then `global`. The other entries of all these tables stay.
- The table of an actor applies only to files that are in the directory of that actor: an actor in `[actors]`, a
  character with a cloned voice of its own, or a creature. Other actors use the files of their race and sex.
- The step logs a warning if no file of the run is for the speaker of a table.
- Do not use the name of a voice of your server (for example `dunmer-m`) as a table. If two races use the same
  voice, write the entry for each race, or put it in `global`.

#### CMU symbols

If a plain spelling does not give the correct sound, you can give OmniVoice the sounds. Write the symbols of the
[CMU Pronouncing Dictionary](http://www.speech.cs.cmu.edu/cgi-bin/cmudict) in brackets, in upper case, with a space between
them:

```toml
[pronunciation.global]
"Balmora" = "[B AE0 L M AO1 R AH0]"
"Hla Oad" = "[HH L AA1] [UW1 AA0 D]"   # one pair of brackets for each word
```

- Only OmniVoice is known to read these symbols. A different model can say the letters.
- Put a stress digit after each vowel: `1` is the primary stress, `2` the secondary stress and `0` no stress.
- The symbols are only for the sounds of American English. For a sound of a different language, use the nearest symbol.
- OmniVoice counts each symbol and digit when it calculates the length of the audio. Thus the symbols make a line slower. For
  audio.cpp with `method = "inline"`, the step corrects this with the field `speed`. It also uses your `speed` in
  `[tts.fields]`, if you set one. For a different server, there is no correction: use a plain spelling if it is sufficient.
- Write the symbols only in `[pronunciation]`. In `[overrides]`, the step removes them as a stage direction.

The tests are in [ADR-0030](adr/0030-cmu-symbols-in-the-dictionary.md).

## The audio files

The step makes one MP3 file for each line: mono, 64 kbps CBR, with a peak of −1 dBFS as the files of VoV. Thus all
voices and all models have the same level.

The step asks the server for WAV. If the server does not accept WAV (HTTP 400, 415 or 422), the step asks for MP3, and
the log tells you this. These files have two MP3 encodings: use a server that can send WAV if possible. A line fails if
the server sends a format that is not WAV or MP3. For the details, see
[ADR-0019](adr/0019-voices-peak-normalization.md).

### Normalize old files

mwpipe 1.18 and earlier did not change the level of the files. In mwpipe 1.19, the peak of approximately one file in
five was 0.5 to 1 dB too low. The step does not change the files that are in the cache already. To give them the new
level, use `voices normalize` one time. It does not use the TTS server:

```sh
./mwpipe.sh --dry-run voices normalize   # count the files that need a new gain, write nothing
./mwpipe.sh voices normalize
```

Each changed file gets a second MP3 encoding, thus it loses a small quantity of quality. Listen to some files before and
after. A file with the correct level, or that is silence, stays as it is. Thus a second run changes nothing. For the
best quality, remove the directory `voices/` in the cache instead: then the step sends all lines to the server again.

## Models and speed

A TTS model that clones voices can need many seconds for one text. These settings have the largest effect:

- `model`: OmniVoice gave the closest voices in listening tests, with LocalAI (`omnivoice-cpp-hq`). There, it needs about
  13 s for one line on an AMD RX 6600 (Vulkan) and about 32 s on an Apple M4. `qwen3-tts-llamacpp` (Qwen3-TTS) needs 3
  to 5 s, but its voices are less close.
- `reference_seconds` in `[cloning]`: a shorter clip makes each line faster (see
  [Cloned and designed voices](voices-cloning.md#the-length-of-the-clip)).
- `concurrency`: the number of requests at the same time (default 1). audio.cpp and LocalAI make the requests for one model
  one after the other. But with 2, the server does not wait for the network between two lines. With a rented GPU, this made
  the step 2 times faster.
- `batch`: the number of lines in one request, from 1 to 64 (default 1). Only audio.cpp has this function, with
  `method = "inline"`. With `concurrency = 2`, batches of 4 lines made the step 1.15 times faster with CUDA and 1.2 times
  faster with Vulkan. Larger batches were not faster. On a CPU, a batch is not faster. A batch needs more memory: if it
  fails, mwpipe logs a warning and makes its lines one at a time. The numbers are in
  [ADR-0028](adr/0028-batches-of-lines.md).

A change of the model, of a voice or of its clip makes all files of the voice again.

### Language

To tell the TTS model the language of the lines, set `language` in `config/voices.toml`:

```toml
[tts]
language = "en"
```

Without `language`, mwpipe sends no language, and OmniVoice finds it from the text. The author of Morrowind Voice
Generator says that `"en"` gives slightly better audio with OmniVoice. mwpipe has no listening test of this. To compare
the voices before a full run, set `language` and use `voices preview`.

- The value applies to all lines and all servers. mwpipe does not check it. OmniVoice accepts an ISO code (`"en"`) or
  an English name (`"English"`). It rejects a language that it does not know, and then the line fails.
- LocalAI gives the value to the model. A different server can ignore it.
- **A change of `language` makes all files again**, because the language changes the audio. Without `language`, the
  files in the cache stay good.

### The seed

A TTS model uses random numbers. The seed selects them: the same seed gives the same audio for the same text. mwpipe
sends no seed by default, because the name of the field is different for each server:

| Server | Without a seed | Field for the seed |
| --- | --- | --- |
| audio.cpp | Different audio each time | `seed` |
| LocalAI (OmniVoice) | The same audio each time | `seed` in `params` |

With LocalAI, add a random seed to `config/voices.toml`. Else you get the same audio when you make a line again:

```toml
[tts.fields]
params = { seed = "{random_seed}" }
```

- mwpipe adds the fields of `[tts.fields]` to each speech request, for all servers and all voices.
- `{random_seed}` is a new random number for each request, from 0 to 2147483647. It is always a text. For a fixed seed,
  write a value in its place, for example `"7"` for LocalAI.
- `[tts.fields]` does not change the names of the files in the cache. Thus a change of it does not make files again.
- A field must not be in `[cloning.fields]` too.

## More TTS servers

The step can use more than one TTS server at the same time, for example LocalAI on this computer and LocalAI on
a second computer of your network. `model` and `[cloning]` apply to all servers. Thus you can use audio.cpp together with
audio.cpp, or LocalAI together with LocalAI, but not audio.cpp together with LocalAI. Add each other server to
`config/voices.toml`:

```toml
[tts]
endpoint = "http://host.docker.internal:8080/v1"   # the first server
model = "omnivoice-cpp-hq"

[[tts.servers]]
endpoint = "http://federated.local:8080/v1"
# name = "federated"   # default: the host name of the endpoint
# concurrency = 1      # each server has its own values: see Models and speed
# batch = 1
```

All servers take their lines from one queue: when a server is free, it takes the next line. Thus a fast server
makes more lines than a slow one, and you do not set a share. Each server gets its own LocalAI voice profiles
(`method = "localai"`): mwpipe makes them on each server and keeps them in `<state>/voice-profiles.json`, for
each endpoint.

If a server does not answer at the start, the step logs a warning and uses the other servers. If a server stops
during the step, its line goes back to the queue and the other servers make it. The step stops only if no
server answers.

If the connection breaks during a line, or a proxy answers with HTTP 429, 502, 503 or 504, mwpipe sends the
line again to the same server, after 2 and then 4 seconds, while the server answers. It tries each line 3
times. This helps with a pod behind a proxy (RunPod) that closes some connections. An HTTP 500 is an error of
the line, and mwpipe does not send it again.

The keys go in `secrets/tts_api_key`, one line for each server, as `name=key`. The name is the `name` of the
server, or the host name of its endpoint. A line without a name is the key of the first server (`[tts]`).
Thus an old file with one key stays correct. mwpipe sends each key only to its server.

```text
federated.local=lai-...
host.docker.internal=lai-...
```

The second computer must accept connections from your network: start LocalAI there with an address such as
`0.0.0.0:8080`, not `127.0.0.1:8080`, and give it an API key. If the mwpipe container cannot find a `.local`
host name, use the IP address of the computer in `endpoint`, and set `name` to the name of its key.

On an AMD GPU, LocalAI can choose the ROCm build of a backend, also for a GPU that ROCm does not support (for
example the RX 6600). If the model does not load, install the Vulkan build (`vulkan-omnivoice-cpp`) in LocalAI
and set `backend: vulkan-omnivoice-cpp` in the configuration of the model.

## Estimate the time and the cost

The step writes its reports on stdout, and the log on stderr. The reports give the counts of the lines, the files
and characters for each voice, and the files, texts and characters for each source. A text can be the audio of
many files, thus the TTS time depends on the texts and their characters, not on the files.

Each run measures the time of its texts (without the first text: the server can load the model then). If the run
has at least 10 texts, the step saves the rate in `<state>/voices-rate.json`. The rate includes all servers of
the run. Then each run and each dry run with the same `model` estimates the hours for the texts that are not in
the cache, in total and for each source:

```text
voices: estimate of the time for the texts that are not in the cache
rate: 0.40 s for each text + 2.1 s for each 100 characters (99 texts measured with tts)
source         hours  texts  characters
Morrowind.esm   23.0  15520     3655210
Tribunal.esm     4.1   2702      641309
(all sources)   50.4  33991     7999430
```

To get the cost on a rented server:

1. Set the servers that you will rent in `voices.toml`, and set `limit = 100` in `[lines]`.
2. Run the step once. Its texts stay in the cache: the full run does not make them again.
3. Do a dry run with `--json` for each set of settings (for example `greetings_only = true` and `false`). Give
   the output to `scripts/voices-cost.py` with the price for one hour of all the servers that you rent together:

   ```sh
   ./mwpipe.sh --dry-run --json voices | scripts/voices-cost.py 0.22
   ```

   The scripts in `scripts/` need Python 3.9 or later, and no other packages. On macOS, install Python with
   the Xcode Command Line Tools (`xcode-select --install`) if `python3 --version` does not work.

The script writes the rate, and the hours and the cost for each source and in total. The estimate is good only
for the servers of the measured run: other servers, or a different `concurrency` or `batch`, need a new test run. The rate is
a fit of the measured texts, thus a small test run gives a less accurate estimate.

## The reports as JSON

With `--json`, mwpipe writes no tables. At the end of the command, it writes one JSON object on stdout. The log
stays on stderr. If the command stops with an error, mwpipe writes no JSON object. `--json` does not work with
`voices export -`, because the export then writes the ZIP file on stdout.

The object of the voices step has these fields in `voices` (a field is missing if the step has no data for it):

| Field | Contents |
| --- | --- |
| `counts.lines` | The counts of the lines: `lines` (VoV can play them), `changed` (by mods), `no_speaker`, `elsewhere` (only for actors that are not in the game world or not in the cell of the line), `macros_skipped`, `overrides_skipped` (an empty text in `[overrides]`), and `rank_files` (the files for a rank of the player). |
| `counts.voices` | A list: `voice`, `files` and `characters` for each voice. |
| `counts.sources` | A list: `source`, `files`, `texts` and `characters` for each source, in the order of the files. |
| `counts.files`, `counts.texts` | The number of files and of texts. |
| `counts.characters`, `counts.text_characters` | The characters of all files (a text with many files counts many times), and of all texts (each text counts one time). |
| `changed` | Only with `--show-modifications`: a list of the lines whose text a mod changed: `id` (the info ID), `source`, `old` and `new` (the texts). |
| `skipped` | The files that the voice `skip` removes: race/sex (or `creature`) and the number of files. |
| `macros` | A list of the text macros that have no value: `written`, `lines`, `example` and `skipped` (true if `skip_macros` lists the macro). |
| `preview` | Only for `voices preview`: a list of its files: `path` (below `Sound/Vo/AIV`), `speaker`, `voice`, `text`, and `file` (the name in the folder, or null without audio or in a dry run). |
| `forget` | Only for `voices forget` with a filter: `files` (a list of `path`, `speaker`, `voice`, `text`, and `cached`: true if the cache has its audio), `cache_files` (the number of audio files to remove) and `shared_files` (the number of files outside the filters that use them). |
| `unused` | Only for `voices forget --unused`: the number of `files`, and their `bytes`. |
| `estimate.rate` | The measured rate: `model`, `servers`, `texts` (the measured texts), `seconds_per_text` and `seconds_per_character`. |
| `estimate.hours`, `estimate.texts`, `estimate.characters` | The estimate for the texts that are not in the cache. For `voices forget`: for the removed audio. |
| `estimate.sources` | A list: `source`, `hours`, `texts` and `characters` for each source. |

There is no `estimate` if all texts are in the cache, or if no run measured the rate of the model.

## Move the voices to another computer

You can make the voices on one computer (for example, a computer with a GPU for the TTS model) and play on
a different computer. `voices export` writes the audio of the last `voices` run to a ZIP file.
`voices import` puts that audio into the cache of the other computer, then puts the files into
`GeneratedVoices/<source>.voices/` and adds them to `openmw.cfg`, as the voices step does. The import does not use a TTS
service and does not need `VOICE_CLONING_CONSENT`.

1. On the computer with the TTS service, run the voices step, then export the files:

   ```sh
   ./mwpipe.sh voices
   ./mwpipe.sh voices export - > voices.zip
   ```

2. Copy `voices.zip` and `config/voices.toml` to the other computer.
3. On the other computer, install the same collection, then import the files:

   ```sh
   ./mwpipe.sh --dry-run voices import - < voices.zip   # count the files, write nothing
   ./mwpipe.sh voices import - < voices.zip
   ```

`-` is stdout for the export and stdin for the import. Outside Docker, you can also give a file path.
The step finds the audio of a line by the model, the voice and the text. Thus the two computers must have the
same collection (the same load order) and the same `voices.toml`. The import tells you if the `voices.toml` in
the ZIP file is not the same as yours, and it gives the number of files that have no audio. The import keeps
the files that are already in the cache, and it skips each entry that is not an MP3 file of mwpipe. The total
size of the audio must be less than `--extract-limit`. You can import again after each new export: the
import removes the files that the plan no longer has, as the voices step does.

## Notes for updates

If you go back to mwpipe 1.19 or earlier after `voices forget`, make the audio again first: an old version removes the
files whose audio is not in the cache.

| Version before the update | Effect of the update |
| --- | --- |
| 1.19 and older | The example `voices.toml` uses the [TTS server of `compose.yaml`](#the-tts-server-of-composeyaml), not LocalAI. If you use LocalAI, keep `endpoint`, `model` and `[cloning]` of your file. A different `model` makes all files again. |
| 1.18 and older | The first run makes some lines again: the lines with stage directions, a player name between two commas, or a wrong "a" or "an". It removes the files of the lines without words. |
| 1.18 and older | The defaults of `reference_seconds` (12) and `unique_min_seconds` (10) are now 6. If `voices.toml` does not set `reference_seconds`, the step makes all files of the voice `original` again. To keep the old files and characters, set the old values. |
| 1.19 and older | The step makes all files of the cloned voices (`original`) again, because each reference clip now has silence at its end. This removes the muttering of OmniVoice before the speech ([ADR-0025](adr/0025-silence-after-the-reference.md)). |
| 1.19 and older | The files in the cache keep their old level. See [Normalize old files](#normalize-old-files). |
| 1.11 and older | The next `run`, `voices` or `voices import` adds `.voices` to the names of the directories in `GeneratedVoices/`, and changes the `data=` entries. |
| 1.8 and older | The first run moves the files from `GeneratedVoices/` into the directories of the sources. |
| 1.6 and older | `run --voices`, `run --steps voices`, `export-voices` and `import-voices` are deprecated. They still work, but a later version removes them. |
