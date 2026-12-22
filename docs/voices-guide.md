# Voices (optional)

This guide is part of the user documentation of mwpipe. The [README](../README.md) gives the installation,
the other commands and the input files.

The command `voices` makes voice files for the dialogue lines that have none. Kezyma's
[Voices of Vvardenfell](https://www.nexusmods.com/morrowind/mods/52279) (VoV) plays them.
mwpipe distributes no audio and no voices: your own TTS service makes the files on your computer.

Requirements:

- OpenMW 0.51 or later, and VoV in the collection (with `Voices of Vvardenfell.omwscripts` in the load order).
  Without VoV, the step stops with an error.
- A TTS server with the OpenAI-compatible endpoint `POST /v1/audio/speech` that can send WAV or MP3
  (`response_format: "wav"` or `"mp3"`), for example LocalAI,
  TTS-WebUI, Kokoro-FastAPI or OpenVINO Model Server. The voice `original` with `method = "localai"` (the
  default) also needs the LocalAI endpoint `POST /api/voice-profiles`. For other servers, use the method
  `directory` or `inline` (see [Original voices](#original-voices)).
- `config/voices.toml`: the endpoint, and a voice for each race and sex (or a `default` voice). A key can also be
  a race alone (for example `"t_val_imga"`): it is for both sexes, and a `"race/sex"` key replaces it. A voice is
  `original` (see [Original voices](#original-voices)), `skip` (no files for those lines), or a voice that your
  server knows. The step makes one
  line alone first (an error of the server then stops the step at once), then one line for each voice. If the server rejects a voice, the step stops and shows the entries of
  `voices.toml` that use it.
- If the server needs a key, put it in `secrets/tts_api_key` (the Docker secret `tts_api_key`, see
  [Input and secrets](../README.md#input-and-secrets)). Do not put the key in `voices.toml`. For more servers, see
  [More TTS servers](#more-tts-servers). LocalAI reads its own keys
  only from `LOCALAI_API_KEY` (or `--api-keys`). The example `localai` service has no key and publishes no
  port: only the containers of the compose project can reach it.

```sh
docker compose --profile tts up -d localai       # optional: the example LocalAI service
./mwpipe.sh --dry-run voices                     # count the lines, characters and files to make, make nothing
./mwpipe.sh --dry-run --show-modifications voices # ... and show each line whose text a mod changed
./mwpipe.sh voices                               # make the files (the same as 'voices generate')
./mwpipe.sh voices --progress                    # ... with a progress bar
./mwpipe.sh --detach voices                      # ... in the background (-d); the command shows the log command
./mwpipe.sh voices preview --actor fargoth       # make the files of one character, to listen to them
./mwpipe.sh voices normalize                     # set the peak of the files of mwpipe 1.18 and earlier
./mwpipe.sh voices purge-profiles                # remove all LocalAI voice profiles of the key of mwpipe
```

A run can take many hours. To close the shell during the run, use `./mwpipe.sh --detach`. Do not use
`docker compose run -d`: compose alone runs mwpipe as UID 1000, not as your user, and then mwpipe cannot write
the cache and the state.

Up to mwpipe 1.6, the step was a part of `run` (`run --voices`, `run --steps voices`), and the transfer
commands were `export-voices` and `import-voices`. These forms still work, but they log a warning. A later
version removes them.

The step does these things:

1. It reads the dialogue lines, NPCs and creatures of the load order.
2. It finds the speakers of each line. For each speaker, it finds the file that VoV plays (the same lookup order as VoV).
   Files in BSAs count too, thus the step keeps the lines of voice packs such as Tamriel Rebuilt Voices.
   The step gives a warning about files in directories where VoV does not look, and ignores them.
3. It makes one file for each race and sex that has no file: `Sound/Vo/AIV/<race>/<sex>/<info id>.mp3`.
   An NPC in `[actors]` gets its own file. It also makes again the lines whose text a mod changed.
4. It makes one MP3 file from the audio of the server (see [The audio files](#the-audio-files)), and it writes the
   files to `GeneratedVoices/<source>.voices/`: one directory for each source, each
   with a `data=` entry at the end. The source of a line is the plugin that adds it first, for example
   `Bloodmoon.esm` (directory `Bloodmoon.esm.voices`) or `TR_Mainland.esm`. A plugin that only changes a line (for example Patch for Purists) does
   not change its source. To turn off the voices of one source, remove its `data=` entry from `openmw.cfg`.

### The audio files

The step asks the server for WAV. It applies one gain to the audio, so that the peak is −1 dBFS (as the files
of VoV). Thus all voices and all models have the same level. Then it encodes one MP3 file with LAME: mono, 64 kbps
CBR, the sample rate of the server (ADR-0019). If MP3 does not have that sample rate, the file gets the next
lower MP3 sample rate. The step does not change the level of a line that is silence (a peak below −60 dBFS).

If the server does not accept WAV (HTTP 400, 415 or 422), the step asks for MP3 and decodes it before the gain.
After the first good MP3 answer, the step asks that server only for MP3, and the log tells you this. These files
have two MP3 encodings: use a server that can send WAV if possible. A line fails if the server sends a format
that is not WAV or MP3.

The step does not change the files that are in the cache already. They keep their old level until their text,
voice or model changes. To give them the new level one time, use `voices normalize`:

```sh
./mwpipe.sh --dry-run voices normalize   # count the files that need a new gain, write nothing
./mwpipe.sh voices normalize
```

The command does not use the TTS server. It decodes each file in the cache, applies the gain to −1 dBFS and
encodes the file again with LAME. Then it copies the changed files to `GeneratedVoices/` again. A file whose peak
is less than 0.5 dB from −1 dBFS, or that is silence, stays as it is. Thus you can run the command again, and it
does not change the files that the step makes now. The command uses all CPUs.

Each changed file gets a second MP3 encoding, thus it loses a small quantity of quality. Listen to some files
before and after. For the best quality, remove the directory `voices/` in the cache (`/cache/voices` in Docker)
instead: then the step sends all lines to the server again, and this can take many hours.

The step keeps the audio in the cache, thus a second run sends only new or changed lines.
With `--progress`, the step shows a progress bar while it makes the audio: the number of texts, the rate and the
time that is left. The bar shows only on a terminal. If you also send the output to a file (for example with
`tee`), the file gets the bar updates too. Without the bar, the log gives the count after each 100 texts.
For a test run, set `limit` in `[lines]` (for example `limit = 50`): the step then makes at most that many
texts, with one line of each voice first. The other texts are a sample from all parts of the load order, not
the first texts. The next run continues from the cache.

Up to mwpipe 1.8, all files were in `GeneratedVoices/` itself. The first run after the update moves them into the
directories of the sources, and replaces the `data=` entry. It copies the files from the cache again.

Up to mwpipe 1.11, the directory of a source had the name of the plugin (`GeneratedVoices/Morrowind.esm/`). plox
and gocoverify took these `data=` entries for plugins. The next `run`, `voices` or `voices import` adds `.voices`
to the names of these directories and changes the `data=` entries.

### Listen to one line or one character

Use `voices preview` to examine a voice or a text rule before a long run. The command makes the files of one line
or of one character:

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
- With `--actor`, the command makes the lines with a condition for this character, and the files of its own
  voice (an entry in `[actors]`, or a character with a cloned voice of its own). All other lines of the character
  use the files of its race and sex. Use `--line` for these.
- The command does not write to `GeneratedVoices/`, and it does not change `openmw.cfg` or the manifest. The files
  stay in the cache, thus the next `voices generate` does not send them to the server again.
- The files go to `./voice-preview` next to `mwpipe.sh`. Set `VOICE_PREVIEW_DIR` in `.env` for a different folder.
- Each command replaces the page and the MP3 files of the folder. If the folder has files, but no page of
  `voices preview`, the command stops and removes nothing.
- `limit` in `[lines]` also applies. The page shows "no audio" for a file that the command did not make.

### Make the lines of some plugins first

To make the lines of some sources only, list their plugins in `plugins` in `[lines]`. The source of a line is
the plugin that adds the line first (see above). For example:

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
different from the text in the base game (`Morrowind.esm`, `Tribunal.esm`, `Bloodmoon.esm`, and Patch for Purists if it is in `content=`).
The report of the counts gives the number of these lines (`changed by mods`). With `--show-modifications`, the step also
writes the report of each changed line: the info ID, the source, the old text and the new text.

```text
voices: the lines whose text a mod changed. The step makes them again
info ID  source         old text  new text
2        Morrowind.esm  Bye.      Goodbye.
```

The source is the plugin that adds the line first, not the mod that changes it. Use a dry run with `--show-modifications`
to examine the changes before the step makes the audio: `./mwpipe.sh --dry-run --show-modifications voices`.

### Estimate the time and the cost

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
for the servers of the measured run: other servers, or a different `concurrency`, need a new test run. The rate is
a fit of the measured texts, thus a small test run gives a less accurate estimate.

### The reports as JSON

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
| `estimate.rate` | The measured rate: `model`, `servers`, `texts` (the measured texts), `seconds_per_text` and `seconds_per_character`. |
| `estimate.hours`, `estimate.texts`, `estimate.characters` | The estimate for the texts that are not in the cache. |
| `estimate.sources` | A list: `source`, `hours`, `texts` and `characters` for each source. |

There is no `estimate` if all texts are in the cache, or if no run measured the rate of the model.

The step takes a long time: a complete Morrowind collection has more than 50,000 texts, and a TTS model that
clones voices can need many seconds for one text. Thus the defaults of `voices.toml` make a short first run:

- `greetings_only = true` in `[lines]`: only the greetings. VoV's greetings-only mode needs no more. Set `false`
  to make all lines.
- `player_ranks = false` in `[lines]`: no files for each rank of the player (see below).
- `plugins` in `[lines]` is not set: the step makes the lines of all sources. See
  [Make the lines of some plugins first](#make-the-lines-of-some-plugins-first).
- `model = "omnivoice-cpp-hq"` in `[tts]`: OmniVoice HQ, the model that gave the closest voices in listening
  tests (Dark Elf and Khajiit men). It needs about 13 s for one line on an AMD RX 6600 (Vulkan) and about 32 s on
  an Apple M4. `qwen3-tts-llamacpp` (Qwen3-TTS) needs 3 to 5 s, but its voices are less close.
- `reference_seconds = 6` in `[cloning]`: the clip of a cloned voice (see below). A shorter clip makes each line
  faster. In blind tests, 20 seconds did not sound better than 12 seconds. In a later test, 6 seconds was a small
  loss of quality against 13.5 seconds. In mwpipe 1.18 and older, the default was 12. The clip is part of the
  cache key of a cloned voice. Thus, if `voices.toml` does not set `reference_seconds`, the step makes all files
  of the voice `original` again. To keep the old files, set `reference_seconds = 12`. The default of
  `unique_min_seconds` is now 6 (it was 10): more characters get a voice of their own. To keep the old
  characters, set `unique_min_seconds = 10`.
- `concurrency = 1` in `[tts]`: LocalAI makes the requests for one model one after the other. More requests at
  the same time do not make the step faster there.

A change of `model` makes all files again, because the model is part of the cache key.

## Language

To tell the TTS model the language of the lines, set `language` in `config/voices.toml`:

```toml
[tts]
language = "en"
```

Without `language`, mwpipe sends no language, and OmniVoice finds it from the text. The author of Morrowind Voice
Generator says that `"en"` gives slightly better audio with OmniVoice. mwpipe has no listening test of this.

- The value applies to all lines and all servers. mwpipe does not check it. OmniVoice accepts an ISO code (`"en"`) or
  an English name (`"English"`). It rejects a language that it does not know, and then the line fails.
- LocalAI gives the value to the model. A different server can ignore it.
- The language is part of the cache key, because it changes the audio. **A change of `language` makes all files
  again.** Without `language`, the files in the cache stay good.

To compare the voices before a full run, set `language` and use `voices preview`.

## Text overrides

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

The step applies the overrides first. Then it applies the other rules to the new text: the macros and the
pronunciation. The subtitles of the game do not change. A change of an override makes again only the lines with this
text.

## Pronunciation

A TTS model can say the names of the game incorrectly. Give it a different spelling in `config/voices.toml`:

```toml
[pronunciation.global]             # all speakers
"Seyda Neen" = "Sayda Neen"

[pronunciation."dark elf/m"]       # one race and sex
"Seyda Neen" = "Sayda Nayn"
```

- An entry is a word or a group of words, and its spelling. The spelling is plain English text, not IPA. Do not
  use hyphens in a spelling, because a model can read a hyphen as a word break.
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

- If more than one table has the same words, the most specific table applies: the actor, then the race and sex,
  then the race (or `creature`), then `global`. The other entries of all these tables stay.
- The table of an actor applies only to files that are in the directory of that actor: an actor in `[actors]`, a
  character with a cloned voice of its own, or a creature. Other actors use the files of their race and sex.
- The step logs a warning if no file of the run is for the speaker of a table.
- Do not use the name of a voice of your server (for example `dunmer-m`) as a table. If two races use the same
  voice, write the entry for each race, or put it in `global`.

The step applies the dictionary last, after the text macros. The subtitles of the game do not change. A change of
the dictionary makes again only the lines whose spoken text changes. Do a dry run first: the estimate gives the
number of texts to make. To listen to an entry, use `voices preview` (see
[Listen to one line or one character](#listen-to-one-line-or-one-character)).

## Stage directions

Some lines have a text that is not speech, for example "[Chuckles.] Come in." or "I am *hic* fine.". The step removes
each span `(...)`, `[...]`, `*...*`, `<...>` and `{...}` with its text. The subtitles of the game do not change.

- A character without its partner stays ("Yes [he nods.").
- A line that then has no letter gets no file, for example "[The slave is too frightened to talk to you.]".
- This rule has no setting.

mwpipe 1.18 and older sent these texts to the TTS service. Thus the first run after the update makes the lines with
stage directions again, and removes the files of the lines without words. The other lines stay in the cache. In a
large collection, this was less than 1 % of the files.

## More TTS servers

The step can use more than one TTS server at the same time, for example LocalAI on this computer and LocalAI on
a second computer of your network. Each server needs the same `model`. Add each other server to
`config/voices.toml`:

```toml
[tts]
endpoint = "http://host.docker.internal:8080/v1"   # the first server
model = "omnivoice-cpp-hq"

[[tts.servers]]
endpoint = "http://federated.local:8080/v1"
# name = "federated"   # default: the host name of the endpoint
# concurrency = 1
```

All servers take their lines from one queue: when a server is free, it takes the next line. Thus a fast server
makes more lines than a slow one, and you do not set a share. Each server gets its own LocalAI voice profiles
(`method = "localai"`): mwpipe makes them on each server and keeps them in `state/voice-profiles.json`, for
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

Each run calculates the complete set of files again. If a voice pack later supplies a line, the step
removes its own file. The step skips the types that VoV does not play (`voice`, `journal`) and the lines
whose speaker it cannot find. It replaces `%Name`, `%Race`, `%Class`,
`%Faction` and `%Rank` with the names of the game if it knows them from the speaker: one character, the race of
the file, or the conditions of the line. It replaces the other text macros with the values of `[macros]` in
`config/voices.toml`. The log lists the macros that have no value (thus mwpipe removes them), with the number of
lines and an example line. Add a value for them to `[macros]` if a sentence is not complete without them. A line
for all factions that names `%Faction` gets one file for each faction (VoV finds it in the faction directory). To
skip the texts where mwpipe cannot fill a macro, list the macro in `skip_macros` in `[lines]`, for example
`skip_macros = ["%Name", "%Class", "%Rank"]`. VoV then shows only the text of these lines. `skip_macros = true`
skips all lines with macros. A line with `%PCRank` or `%NextPCRank` (for example a promotion) gets one file for
each rank of the player in the faction of the speaker, with the correct rank names, if you set
`player_ranks = true` in `[lines]`. The log gives the number of these files. Without it (the default), VoV shows
only the text of these lines.

VoV writes `VoV: Missing Line at <path>` to `openmw.log` for each line that it cannot play.
The design is in [docs/design/voices.md](design/voices.md).

### The name of the player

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

mwpipe 1.18 and older kept one comma of a name between two commas, and did not correct "a" and "an". Thus the first
run after the update makes these lines again. A change of a value in `[macros]` also makes again only the lines that
it changes. Many lines have `%PCName`, thus do a dry run first.

## LocalAI on a rented GPU

You can rent a GPU for LocalAI, for example a pod on RunPod. The pod has a public URL. Thus you must make sure
that only your accounts can use LocalAI. Use the image `ghcr.io/nausicaea/mwpipe-localai` (from
`docker/localai/`) for this. It is the LocalAI image with a guard script before the entrypoint.

LocalAI makes the first account that registers the admin, also when registration needs an invite. On a new
database, a stranger could register first. The guard script prevents this. Before LocalAI accepts connections
from other computers, the script does these steps:

1. It stops if `BOOTSTRAP_ADMIN_EMAIL` or `BOOTSTRAP_ADMIN_PASSWORD` is empty, not valid, or the text of a
   RunPod secret that does not exist.
2. It starts LocalAI on `127.0.0.1` only, with user authentication (`LOCALAI_AUTH=true`) and registration by
   invite only (`LOCALAI_REGISTRATION_MODE=invite`).
3. If LocalAI has no users, it registers the admin account with this email and password.
4. It signs in with this email and password. If the account is not an admin, it stops.
5. It starts LocalAI again on `LOCALAI_ADDRESS` (default `0.0.0.0:8080`), without the two variables.

Each start takes some seconds more because of these steps. On the first start, LocalAI also downloads the
model files of OmniVoice HQ (see the next section). If this takes more than 30 minutes, increase
`LOCALAI_GUARD_TIMEOUT` (seconds).

### The pinned model

The image always installs the same version of OmniVoice HQ (`omnivoice-cpp-hq`). Thus a new pod makes the same
voices as the last one:

- The backend `omnivoice-cpp` is in the image, with the LocalAI version of the image. LocalAI does not download
  the latest build of the backend.
- `docker/localai/models.yaml` gives the model files with a fixed Hugging Face commit and their SHA-256.
  LocalAI downloads them at each start if they are missing or different (`LOCALAI_PRELOAD_MODELS_CONFIG`).

Do not put `omnivoice-cpp-hq` in `LOCALAI_MODELS`: the gallery entry of LocalAI with that name changes with
the master branch of LocalAI. The guard script stops if `LOCALAI_MODELS` has it. You can put other models in
`LOCALAI_MODELS`.

If `LOCALAI_BACKENDS_PATH` already has a backend `omnivoice-cpp` (for example `cuda12-omnivoice-cpp` on a network
volume from an earlier pod), that backend replaces the backend of the image. The guard script writes a warning
to the log. Remove the folder of that backend to use the pinned version.

Renovate makes a pull request for a new LocalAI version (the base image, the backend and the base config of the
model together) and for a new commit of the model files. The workflow `renovate-hashes` adds the new SHA-256
values of the model files to that pull request. A new version can change the voices: test it on a pod before
you start a long run.

### Procedure: prepare the RunPod template

1. In the RunPod console, open **Secrets**.
2. Make the secret `localai_admin_email` with the email address of the admin account.
3. Make the secret `localai_admin_password` with the output of `openssl rand -base64 32`. The script accepts
   only letters, digits and `+/=._~-`, and 20 to 72 characters. LocalAI also refuses a password that is easy
   to guess. If LocalAI refuses the password, the log of the pod shows the reason.
4. Make a pod template with these settings:
   - Container image: `ghcr.io/nausicaea/mwpipe-localai:<tag>` (for example `v5.2.0-gpu-nvidia-cuda-12`).
   - HTTP port: `8080`. Do not expose other ports. Do not start SSH or Jupyter.
   - Volume mount path: `/data`.
   - Environment variables:

     ```text
     BOOTSTRAP_ADMIN_EMAIL={{ RUNPOD_SECRET_localai_admin_email }}
     BOOTSTRAP_ADMIN_PASSWORD={{ RUNPOD_SECRET_localai_admin_password }}
     LOCALAI_MODELS_PATH=/data/models
     LOCALAI_BACKENDS_PATH=/data/backends
     LOCALAI_CONFIG_DIR=/data/configuration
     LOCALAI_DATA_PATH=/data/state
     LOCALAI_ADDONS_ENABLED=false
     ```

5. Keep the template private.

### Storage for `/data`

Use a network volume of 15 GB or more for `/data`. OmniVoice HQ and its CUDA backend use about 6 GB. With a
second model, for example `qwen3-tts-cpp-1.7b-voicedesign` for the designed voices, they use about 9 GB. A network volume keeps the models, the user database and the voice profiles when you delete the pod. A
template cannot attach a volume: select the network volume when you make the pod, and mount it at `/data`.

- A network volume is in one data center. A pod with it can start only there. Select a data center that has
  free GPUs of the type that you want.
- A pod volume also works, but it stays on one host. If that host has no free GPU, the pod cannot start.
- Do not use a global volume for `/data`. It has no permission bits and no file locking. LocalAI cannot install
  its models there, and the SQLite user database can become damaged.

The first start downloads the models and the backends (about 10 minutes). The log of each start shows lines
such as `chown: changing ownership of '/data/...': Operation not permitted`. The network volume does not keep
the owner of a file, but LocalAI can write to it. You can ignore these lines.

Put all data folders under `/data`. On a pod volume, the entrypoint of LocalAI gives `/data` to the user of
LocalAI (uid 10001). LocalAI cannot write to a pod volume at another path, and then it does not start.

### Procedure: make the pod and the key with the script

`scripts/runpod-localai.py` does the steps of the next procedure for you. It runs on your computer and needs
Python 3.9 or later, and no other packages. It makes a pod from the template (or uses a pod that you give with `--pod`), waits until
LocalAI accepts connections, and then makes the account `mwpipe` (role `user`) and an API key for it. It
removes the account `mwpipe` of an earlier run, with its keys. Then it checks that the key gives the models,
writes the key to `secrets/tts_api_key` (the line `runpod=<key>`), and writes the endpoint of the pod to
`config/voices.toml`.

1. Make a RunPod API key with read and write access, and put it in `secrets/runpod_api_key`. Alternatively,
   set `RUNPOD_API_KEY`.
2. Set `name = "runpod"` in `[tts]` of `config/voices.toml` (or give another name with `--name`).
3. Run the script with the ID of the template and the GPU type:

   ```sh
   scripts/runpod-localai.py --template <template-id> "NVIDIA RTX A4000"
   scripts/runpod-localai.py --template <template-id> --wait --stop-after 24 "NVIDIA GeForce RTX 4090"
   scripts/runpod-localai.py --template <template-id> --cloud SECURE --network-volume <volume-id> "NVIDIA RTX A4000"
   scripts/runpod-localai.py --pod <pod-id>          # a pod that already runs, for example from the queue
   ```

4. Type the email and the password of the admin account when the script asks for them: the values of the
   secrets `localai_admin_email` and `localai_admin_password`. Alternatively, set `LOCALAI_ADMIN_EMAIL` and
   `LOCALAI_ADMIN_PASSWORD`.

The script makes a Community Cloud pod with a pod volume of 20 GB at `/data` (`--cloud`, `--volume`). Without a
network volume, each new pod downloads the models again and has a new user database. Thus run the script for
each new pod. With `--wait`, the script waits until a GPU is free: on Secure Cloud in the queue of RunPod, on
Community Cloud with a new try each 5 minutes. `--stop-after` stops the pod after the given hours; the queue of
RunPod does not accept it.

The script does not write a key or a password to the terminal or on a command line. On Community Cloud, the
owner of the host can read the container, its environment and `/data`. Use an admin password that you use for
nothing else.

### Procedure: make the key for mwpipe

The admin account has all permissions. Do not give its password or its keys to mwpipe.

1. Start the pod. Wait until the log shows `localai-guard: starting LocalAI on 0.0.0.0:8080`.
2. Open `https://<pod-id>-8080.proxy.runpod.net` and sign in with the admin account.
3. Make an invite link, and register the account `mwpipe` with it. This account has the role `user`: it can
   make speech and voice profiles, but it cannot change models, backends or settings.
4. Sign in as `mwpipe`, and make an API key on the **API keys** page.
5. Put the key in `secrets/tts_api_key`, and set the endpoint in `config/voices.toml`:

   ```toml
   [tts]
   endpoint = "https://<pod-id>-8080.proxy.runpod.net/v1"
   ```

If the log shows `the email and password of BOOTSTRAP_ADMIN_* are not those of an admin account`, the pod does
not start LocalAI for other computers. Examine the secrets. If they are correct, another person registered first
on an old database: remove `/data/state/database.db`, and start the pod again.

Stop the pod when the step is complete. RunPod charges for a pod while it runs. To compare the cost of GPUs,
use `scripts/voices-cost.py` (see [Estimate the time and the cost](#estimate-the-time-and-the-cost)).

## Original voices

The voice `original` (the default of the example `voices.toml`) makes the new lines sound like the voice
actors of the game. The TTS model must clone a voice from a reference clip, for example OmniVoice HQ
(`omnivoice-cpp-hq` in LocalAI) or Qwen3-TTS (`qwen3-tts-llamacpp`). You do not set up voices on the server. mwpipe does these things:

1. It finds the voiced lines of the game: their sound files (`Sound/Vo/...`, loose or in a BSA) and their words.
   A line for a race and sex gives a clip of that voice. A line for one character, or a `Say` in the script of
   one character, gives a clip of that character.
2. It joins some of these clips into one WAV clip (24 kHz, mono) of about `reference_seconds` seconds
   (default 12), with their words as the transcript. The greetings come first, because they have the normal
   speaking voice. Then come the lines of scripts and the other topics, and the attack and flee shouts last.
   mwpipe does not use the cries of pain (Hit) and the quiet mumbling (Idle).
3. It gives the clip to the TTS service, with the `method` of `[cloning]`:
   - `localai`: a LocalAI voice profile (`POST /api/voice-profiles`). mwpipe keeps the profiles in
     `state/voice-profiles.json` and makes a new one only if the clip changes or the server lost it.
     LocalAI gives a user who is not an administrator at most 20 profiles (and 100 MiB of clips). With more
     cloned voices than `max_profiles` (default 20) in `[cloning]`, the step makes the lines in groups of
     voices, one group after the other. If the server has no room for a new profile (HTTP 409), mwpipe
     removes the profiles that it made for earlier groups, and makes the profile again. Profiles that you
     made yourself on the server, for example with the voice designer, also use the limit: if the step
     stops with HTTP 409, remove some of them, or set a lower `max_profiles`. With the key of an
     administrator, set `max_profiles = 0` (no limit).
     `./mwpipe.sh voices purge-profiles` removes all profiles that the key of mwpipe can see on the servers
     of `[tts]`, also the profiles that you made yourself. The next run makes the profiles of mwpipe again.
     Add `--dry-run` to count the profiles first: `./mwpipe.sh --dry-run voices purge-profiles`.
   - `directory`: `<name>.wav` and `<name>.txt` in a folder that the server reads. `compose.yaml` mounts
     `TTS_REFERENCE_DIR` (default `./references`) at `/references`. Give your server the same folder.
   - `inline`: the clip in each speech request, in JSON fields that you set in `[cloning.fields]`.

With `unique_actors = true`, each character with voice files of its own (for example Vivec or Dagoth Ur)
gets its own voice and its own actor directory. A clone of a short clip is weak: a character with less than
`unique_min_seconds` (default 6) of usable voice files keeps the voice of its race and sex. An entry in
`[actors]` replaces that voice; `"original"` there has no minimum. A race from a
mod with no voice files needs a voice of your server in `[voices]`, hand-picked clips of another race in
`[cloning.references]`, a [designed voice](#designed-voices), or `skip`; the step stops and names it. For example, to make no files for two races of
Tamriel Rebuilt:

```toml
[voices]
default = "original"
"t_val_imga" = "skip"        # both sexes
"t_els_ohmes/f" = "skip"     # only the women
```

The log gives the number of skipped files for each race and sex. A character of a skipped race that has a voice
of its own (`unique_actors`, or an entry in `[actors]`) still gets its files.

In blind listening tests with OmniVoice HQ and eight voices, the automatic clip did well: it was better than clips
of other lines that rules picked, and 12 seconds of it sounded the same as 20 seconds. Each line takes about a
third less time with 12 seconds. A later test gave approximately 1.2 seconds less for each line with 6 seconds
than with 13.5 seconds, with a small loss of quality. Thus the default is 6 seconds. If a voice sounds wrong to
you, pick its lines yourself in `[cloning.references]`: the name of the reference ("race/sex", or the actor ID of
a character) and the sound files of voiced lines of the game, relative to `Sound`. For example, these lines gave a
rougher Dark Elf voice and a more Khajiit-like voice than the automatic clip, in a listening test that was not
blind:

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

Some characters have more than one actor ID, for example `svenja snow-song` and `svenja_outside`. NPCs with
voice files and the same name, race and sex share one voice, and mwpipe makes each of their texts one time.

The step sends clips of the game voices to your TTS service only after you allow it: set
`VOICE_CLONING_CONSENT=yes` in `.env`. Set it only if you have the right to clone these voices. mwpipe
distributes no clip and no generated audio. The cache key of a line uses the hash of the clip, thus the method
does not change the cache, and a different clip makes the lines again.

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
   character that is not a letter, a digit or `_`: `t_val_imga-m.wav` for `t_val_imga/m`.
   For MOSS-VoiceGenerator, keep the sample text shorter than 200 characters. MOSS makes a longer text in
   parts, and each part gets a different voice. The page shows a warning.
   For FireRedTTS3, the language must agree with the sample text. A wrong language breaks the speech. The page
   shows the 24 languages and the Chinese dialects of FireRedTTS3. "Automatic" finds the language from the
   script of the text. For a text in Latin letters (other than English or Vietnamese), select the language.
   Maya1 speaks only English: for a text in a different language, the page shows a warning.
   The page removes the silence at the start and at the end of each sample (some models, for example Maya1,
   add some seconds of silence).
   For an accent, write the sample text in the language of the accent (for example Russian), and write the
   description without the accent. The voice-design models do not apply an accent from the description.
   mwpipe clones the voice for the English lines, and the clone keeps some of the accent. To hear an English
   line before the voices step, save a profile and use "Test" with the clone model of mwpipe. The page saves
   the profile without a language, as mwpipe does. "Test" sends no language: if you set `language` in
   `voices.toml`, the lines of mwpipe can sound different.
   For a creature, select an effect in step 4 of the page (golem, toad, corrupted, dragon, automaton, reptile,
   serpent, gorilla, zombie, boar, crow, feline). The voice-design models make only human voices. The effect changes the sample before the
   export and before "Save profile", and mwpipe clones the changed voice for each line. Low effects survive
   cloning best. Effects that change in time (the tremolo of feline and serpent, the hum of automaton) survive
   less. Listen to the clone with "Test" before you run the voices step.
5. Put the files in `./designed-voices` next to `mwpipe.sh` (set `DESIGNED_VOICES_DIR` in `.env` for a
   different folder), and run the voices step again.

The example `voices.toml` sets `designed_dir = "/designed-voices"` in `[cloning]`. If your `voices.toml` is
older, add this line. A designed voice needs the voice `original` for its race and sex (for example
`default = "original"`), or for the character in `[actors]`. The clip must have 3 to 60 seconds. The step stops
if a file name is not a race and sex or an actor ID of the load order, if the `.txt` file is missing, or if
`[cloning.references]` also has the same voice. A new clip makes the lines of that voice again.
`VOICE_CLONING_CONSENT=yes` is necessary also for designed voices.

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
