# Design note: the `voices` step

Status: implemented, except the sections marked "Later". This note tells how the step works. The
[voices guide](../voices-guide.md) tells how to use it. These records give the decisions:
[ADR-0011](../adr/0011-voices-step.md) (the step), [ADR-0013](../adr/0013-voices-command.md) (the command),
[ADR-0014](../adr/0014-voices-by-source.md) (one directory for each source),
[ADR-0018](../adr/0018-voices-text-rules.md) (the spoken text),
[ADR-0019](../adr/0019-voices-peak-normalization.md) (the audio format),
[ADR-0026](../adr/0026-voices-filters-and-forget.md) (the filters and `voices forget`) and
[ADR-0029](../adr/0029-voices-keyword-and-limit.md) (`--keyword` and `--limit`).

## Modules

`src/pipeline/voices.rs` starts the step. These files in `src/pipeline/voices/` have its parts:

| File | Contents |
| --- | --- |
| `generation.rs` | The servers that answer, and the groups of cloned voices |
| `references.rs` | The characters with a voice of their own, and the clips of each reference |
| `commands.rs` | `voices normalize`, `voices export`, `voices import` and `voices purge-profiles` |
| `preview.rs` | `voices preview` |

The other files are in `src/voices/`:

| File | Contents |
| --- | --- |
| `config.rs` | `voices.toml` and its defaults |
| `records.rs` | The dialogue records, NPCs and creatures of the load order (with the reader `src/tes3.rs`) |
| `plan.rs` | The plan: the speakers of each line, and the files to make |
| `filter.rs` | The filters of `voices generate`, `voices preview` and `voices forget` |
| `forget.rs` | `voices forget`: the audio to remove from the cache, and its reports |
| `jobs.rs` | The jobs: the voice, the text and the cache key of each file, and the reports |
| `text.rs`, `english.rs`, `pronunciation.rs` | The spoken text, the rules only for English, and the dictionary |
| `target.rs` | The meaning of a target directory: a creature, or an NPC |
| `cache.rs` | The files to make (`Job`), and their audio in the cache |
| `tts.rs` | The client for the TTS servers |
| `speed.rs` | The speed correction for lines with CMU symbols (ADR-0030) |
| `generate.rs` | The texts of a run, and the workers that ask the servers for them |
| `output.rs` | The output directory and its manifest |
| `cloning.rs`, `cloning/http.rs` | The voice `original`: the reference clips, and the client for the cloning server |
| `audio.rs` | Decode, set the peak, and encode MP3 with LAME |
| `estimate.rs` | The rate and the time estimate |
| `normalize.rs`, `preview.rs`, `transfer.rs` | `voices normalize`, `voices preview`, `voices export` and `voices import` |

## Scope

- The step reads the final `openmw.cfg` of an installed collection. It does not change `content=`.
- Target: OpenMW 0.51 or later. VoV includes an OpenMW 0.51 Lua script (`Voices of Vvardenfell.omwscripts`).
  It needs no patch plugin and no Lua helper. mwpipe cannot see the OpenMW version from the container.
- Out of scope: OpenMW 0.49 and 0.50, MWSE, and Kezyma's Windows extractor (it needs .NET, it has no license, and it
  supports only ElevenLabs).

## How VoV plays a line on OpenMW 0.51

Source: `scripts/AIVoices/player.lua` and `global.lua` in the VoV archive.

1. The player script receives the `DialogueResponse` engine event: `actor`, `type`, `recordId`, `infoId`.
2. It ignores the types `voice` and `journal`. In greetings-only mode, it ignores all types except `greeting`.
   The user can mute each persuasion outcome. These are run-time settings in the game.
3. It gets the inputs from the speaker:
   - NPC: race (record ID, lower case), sex (`m` or `f`), actor ID, the NPC's **first** faction, and the
     **player's** rank in that faction (only if the player is a member).
   - Creature: the actor ID only.
4. It finds the first file that exists in the VFS, in this order (below `Sound/Vo/AIV/`):

   | # | Path |
   | --- | --- |
   | 1 | `<race>/<sex>/<actor>/<faction>/<rank>/<info>.mp3` |
   | 2 | `<race>/<sex>/<actor>/<faction>/<info>.mp3` |
   | 3 | `<race>/<sex>/<actor>/<info>.mp3` |
   | 4 | `<race>/<sex>/<faction>/<rank>/<info>.mp3` |
   | 5 | `<race>/<sex>/<faction>/<info>.mp3` |
   | 6 | `<race>/<sex>/<info>.mp3` |
   | 7–11 | the same without race and sex, below `creature/` |

   A creature has no race, so its lookup starts at `creature/`.
   `creature/<info>.mp3` (row 11) is the last fallback for **every** speaker.
5. The global script plays the file with `core.sound.say`. Thus lip-sync works.

Results for the design:

- The lookup uses `vfs.fileExists`. Thus files in BSAs count too (Tamriel Rebuilt Voices ships BSAs).
- The faction rank in the path is the rank of the player, not of the NPC, counted from 1 (OpenMW Lua). It lets
  one NPC say a line in different voices or text for different player ranks. mwpipe uses it for the lines with
  `%PCRank` and `%NextPCRank` (see [Text macros](#text-macros)).
- Greetings-only mode and the persuasion mutes are run-time settings. The step needs no option for them.
  An optional `greetings_only` filter can reduce the generation time.
- The step never generates lines of the type `voice` or `journal`.

## Procedure

1. **Find VoV.** Look for `scripts/AIVoices/player.lua` in the `data=` directories. If it is not there, stop.
2. **Extract.** Read each plugin in `content=`, in load order, with the TES3 reader of mwpipe
   (`src/tes3.rs` and `src/voices/records.rs`; it reads only the record types that it needs, so mwpipe does
   not need `tes3conv`). Keep the last version of each dialogue line (INFO record), and of each NPC, creature
   and race record. Keep the topic type, the speaker conditions (actor, race, sex, faction, class, cell) and
   the text. Also find where each actor can be:
   - The cells of its references (CELL records). The name of an exterior cell for the dialogue is its name,
     else the name of its region (REGN), else "wilderness". For an exterior, the 8 cells next to it count
     too, because the player can talk to the actor from the next cell.
   - An actor that no reference, script, dialogue result (BNAM) or leveled creature list (LEVC) names is not
     in the game world. The step makes no lines for it (for example `dialog placeholder`, an unused actor of
     Morrowind.esm).
   - An actor that a movement command moves can be in all cells. So can an actor without references (a
     leveled list or a script makes it). The command `AiTravel`, `AiFollow`, `AiEscort`, `PositionCell`,
     `Position` or `MoveWorld` moves its subject: the target before `->`, else the actor that runs the
     script (its owner, the target of `->StartScript`, or the speaker of a dialogue result with an actor
     condition). `Player->...` moves no actor. `PlaceAt...` and `PlaceItem...` put their first argument into
     the world.
3. **Find the speakers.** For each line, find the NPCs and creatures in the load order that can say it.
   Use these conditions: actor, race, sex, faction, class, cell. OpenMW compares the start of the cell name,
   without case. Ignore the other conditions (they can only remove speakers).
   If the step removes a speaker by mistake (an NPC that a mod moves with a Lua script, or a companion of a
   generic dialogue), VoV plays the file of the race and sex, if it exists.
4. **Select the target files.** For each line and each speaker, find the path that VoV plays (the lookup
   order above), with the files that exist now in the VFS (the `data=` directories and the BSAs in
   `fallback-archive=`; reuse `textures::bsa_names`). If VoV finds a file, skip the line for that speaker.
   Otherwise, select the target path:

   | Speaker | Target path | Voice |
   | --- | --- | --- |
   | NPC with a voice for its actor in `voices.toml` | `<race>/<sex>/<actor>/<info>.mp3` | that voice |
   | other NPC | `<race>/<sex>/<info>.mp3` | the voice for `<race>/<sex>` |
   | creature | `creature/<actor>/<info>.mp3` | the voice for the actor, or skip |

   One file at `<race>/<sex>/<info>.mp3` serves all NPCs of that race and sex. Thus the number of files is
   at most the number of race and sex combinations that can say the line, not the number of NPCs.
5. **Find changed lines.** A mod can keep an info ID but change the text. Then the VoV file speaks the
   old text. Extract `Morrowind.esm`, `Tribunal.esm` and `Bloodmoon.esm`, and also PfP if it is installed
   (see [Patch for Purists](#patch-for-purists)). If the text of the last version
   is different from the text in the base master, generate the line again, also if a file exists.
   An option disables this check.
6. **Prepare the text.** Replace the text if `[overrides]` has it (an empty value makes no file). Remove the hyperlink
   markup and the stage directions. Replace the text macros (see [Text macros](#text-macros)). Then apply the
   pronunciation dictionary for the speaker (ADR-0018).
7. **Report.** Write the number of lines and the number of characters for each voice. With `--dry-run`, stop here.
   The user can then estimate the time before generation starts.
8. **Generate.** Send each line to the TTS service. Set the peak and encode the MP3 file (ADR-0019). Measure the
   peak of the MP3 file, because the encoding changes it, and encode again if necessary. Store the file in the cache
   (see [Cache](#cache)).
9. **Place.** Copy the files from the cache to `<OPENMW_DATA_DIR>/GeneratedVoices/<source>.voices/Sound/Vo/AIV/...`,
   one directory for each source plugin (ADR-0014).
10. **Register.** Add each source directory as one of the last `data=` entries (the highest priority).
    `configure` keeps them there if the directories exist. The highest priority is necessary for changed lines: VoV
    selects a file by its path first, so a new file must replace the old VoV file at the same path. The step never
    writes a path that a voice pack supplies, except for a changed line. Each run computes the complete set of files
    again, and removes the files of the last run that are not in it. Thus, if a voice pack adds a line later, the next
    run removes the generated file. A run with filters calculates only the files of the filters, and does not change the
    other files and their entries in the manifest.

Race IDs come from the race records. Mods add races (for example Tamriel Rebuilt). The step stops before
generation if a necessary race and sex combination has no voice in `voices.toml`. A `default` voice can
cover all combinations that have no voice.

## Patch for Purists

VoV has a separate module, `01 - Patch for Purists`, with the voices for the lines that Patch for Purists (PfP)
changes. The collection publisher selects this module only when the collection includes PfP, and tests the
collection with `build-collection --install`. mwpipe does not check it.

The check for changed lines (step 5 of the procedure) uses the text of PfP as the base text when
`content=` has `Patch for Purists.esm`. Then the step does not generate again the lines that the VoV PfP module covers.

## Text macros

VoV plays one file for each info ID. The file cannot know the text of a macro, for example the player's name.

| Macro | Action |
| --- | --- |
| `%PCName` | Replace with `"%PCName,"` of `[macros]` if a comma is next to it, else with `"%PCName"`. Without a value (the default), remove it and the commas next to it. The [guide](../voices-guide.md#the-name-of-the-player) has examples. |
| `%PCRace`, `%PCClass`, `%PCRank`, `%PCNextRank`, `%NextPCRank` | The value of `[macros]`, else a neutral word ("outlander", "friend"; `DEFAULT_MACROS` in `english.rs`). `%NextPCRank` has no default: it is in promotion lines ("You are now a %NextPCRank in ..."), where no general word fits. |
| `%Name`, `%Race`, `%Class`, `%Faction`, `%Rank` | The display name (FNAM of the NPC, RACE, CLAS, FACT; the rank name of FACT) from the speaker. One speaker (an actor line or an actor directory): its values; `%Rank` is its rank in its faction (NPDT). Else: the race of the file, and the class and faction conditions of the line. Without a value, the word from the `[macros]` table (default: remove). |
| `%Cell` and other macros | The word from the `[macros]` table (default: remove; `%Cell` becomes "here"). |

After a replacement, the step corrects "a" or "an" before the value: the first letter of the value decides, with a
list of exceptions for the sound. If the value has an article of its own ("a higher rank"), the step removes the
article of the text.

A line without a faction condition that names `%Faction` gets one file for each faction of the NPCs that can
say it, in `<race>/<sex>/<faction>/` (row 5 of the lookup order: the first faction of the NPC). The NPCs without
a faction get the race and sex file. Thus each file has the correct faction name.

A line with `%PCRank`, `%PCNextRank` or `%NextPCRank` (`player_ranks = true` in `[lines]`; the default is `false`) gets
one file for each rank of the player in the faction of the speaker: `<race>/<sex>/<faction>/<rank>/` (row 4), or
`<race>/<sex>/<actor>/<faction>/<rank>/` (row 1) for an NPC with its own voice. The text has the names of the
rank and of the next rank (the last rank stays the last rank). The rank condition of the line limits the ranks,
as in OpenMW: the player's rank (INFO DATA byte 10, from 0) without a faction condition for the player (DNAM)
must be equal; with one, at least that rank in that faction. The file without a rank is for a player who is not
a member: OpenMW then gives the name of the first rank for both macros. mwpipe makes it only if such a player can
hear the line.

`skip_macros` as a list skips only the texts where a listed macro has no value: a line of one character with `%Name` is
still made.

## TTS backend

mwpipe uses one contract: the OpenAI-compatible `POST /v1/audio/speech` endpoint. These runtimes supply it:

| Runtime | Note |
| --- | --- |
| LocalAI | Many backends. It also has an ElevenLabs-compatible API. |
| TTS-WebUI (rsxdalv) | Through its OpenAI TTS API extension, port 7778. |
| Kokoro-FastAPI | CPU or GPU. Preset voices only. |
| OpenVINO Model Server | Intel CPUs and GPUs. |

Docker Model Runner has no TTS backend at this time (llama.cpp, vLLM, SGLang, MLX and Diffusers only).
If it adds one with this API, mwpipe can use it with no change.

The request is:

```json
{"model": "<model>", "voice": "<voice>", "input": "<text>", "response_format": "wav"}
```

The request also has `language` if `[tts]` sets it, and the fields of `[tts.fields]` with a new `{random_seed}` for each
request (LocalAI uses a fixed seed; see [the guide](../voices-guide.md#the-seed)). If the server does not accept `wav`,
mwpipe asks for `mp3` (ADR-0019).

With `batch` larger than 1, a worker sends more lines in one request to `POST <endpoint>/tasks/batch` of audio.cpp
([ADR-0028](../adr/0028-batches-of-lines.md)). Each line has its own clip, thus one batch can have different voices:

```json
{"model": "<model>", "requests": [{"text": "<text>", "voice_ref": {}, "reference_text": "<words>", "options": {}}]}
```

A voice in `voices.toml` is a voice name of the service, or `original`. For a voice name, mwpipe sends only
that name, and the service selects the voice.

### The voice `original`

Most users expect the new lines to sound like the voice actors of the game. A TTS model that clones a voice
from a short reference clip (for example Qwen3-TTS) can do this. The service must get the clip, and the
OpenAI API has no field for it. Thus mwpipe makes the clips, and a setting selects how the service gets them.

1. **Find the clips.** The game has voiced lines: INFO records of the `voice` type with a sound file (`SNAM`,
   relative to `Sound/`) and their words (`NAME`). An actor condition gives a clip of that character, and a race
   and sex condition gives a clip of that race and sex. `Say "<file>" "<words>"` in a script gives a clip of the
   target of `->`, or of the only NPC or creature with that script. mwpipe uses only clips with three words or
   more and no text macros. The order of the clips is: the topic Hello (the normal speaking voice), a `Say` in a
   script, the other topics (Intruder, Thief, Alarm and the topics of mods), then Attack and Flee (shouts). The
   topics Hit (cries of pain) and Idle (quiet mumbling) give no clips, because a clone of them sounds wrong.
2. **Make one reference.** mwpipe reads the clips from the loose files or the BSAs (loose files have priority),
   decodes them (the crate `symphonia`, MP3 only), makes them mono at 24 kHz, and joins them with 0.25 s of
   silence until the clip has `reference_seconds` (default 6, from 3 to 60). The words of the clips are the
   transcript. A voice with less than 3 s of usable clips has no reference.

   `[cloning.references]` replaces the automatic choice for a reference name: a list of sound files (relative to
   `Sound/`, case and `\` or `/` do not matter). `cloning::pick` finds them in the usable clips of all voices of
   the load order and keeps the given order; `reference_seconds` does not apply (at most 60 s). The step stops
   if a file is not a usable clip, if a name is not "race/sex" or an actor ID, or if the files give less than 3 s.

   `designed_dir` adds designed voices: a WAV clip (3 to 60 s, any sample rate, made mono at 24 kHz) and a
   transcript for a reference name, as `<file name>.wav` and `<file name>.txt` (`cloning::file_name`, the same
   names as `method = "directory"`). mwpipe finds the reference name from the file name: the races of the load
   order with each sex, the groups of the NPCs, and the NPC and creature IDs. The step stops if no name or more
   than one name has the file name, or if `[cloning.references]` has the same name. A designed voice replaces the
   automatic clip. `scripts/voice-designer.html` makes these files with a LocalAI voice-design model.

   Listening tests with OmniVoice HQ (December 2026) set the defaults:
   - Hand-picked lines for the Dark Elf and Khajiit men sounded closer than the automatic clip, in a test that
     was not blind. Thus `[cloning.references]` is for single voices that sound wrong.
   - Blind tests, six other voices: rules that pick other lines (low-disposition greetings without race-name
     variants, the longest first or at random) were not better than the automatic clip. It was best in 20 of 40
     lines; each rule in 10. Thus the automatic choice stays.
   - Blind test, six voices: the first 12 s of the automatic clip against all 20 s gave 10 against 14 lines, and
     12 lines with no difference. 12 s made each line about a third faster (12 s against 18 s on an RX 6600),
     thus the default was 12.
   - A test of 2026-12-17: a 6 s clip was approximately 1.2 s faster for each text than a 13.5 s clip, with a
     small loss of quality. The analysis of MVG agrees, thus the default is 6 (ADR-0017).
3. **Give the reference to the service.** The trait `Cloner` returns the voice of the speech requests. The
   settings of `[cloning]` select the method:

| `method` | The service gets the clip | `voice` of the request |
| --- | --- | --- |
| `localai` | a LocalAI voice profile, `POST /api/voice-profiles` (JSON: `transcript`, `audio_base64`, `consent_confirmed`). `<state>/voice-profiles.json` keeps the profiles; mwpipe makes a new one only if the clip changes or the server lost it. | `localai://voice-profiles/<id>` |
| `directory` | `<name>.wav` and `<name>.txt` in `directory`, a folder that the service also reads | the template `voice`, for example `voices/{name}.wav` |
| `inline` | the JSON fields of `[cloning.fields]` (texts, tables, lists) in each request, with `{audio_base64}`, `{text}` and `{name}` | the template `voice` |

The fields of `inline` cannot replace `model`, `voice`, `input` or `response_format`. `<name>` is the
reference name in lower case with only letters, digits, `_` and `-` (`dark-elf-m`, `vivec_god`).

With `unique_actors` (default on), each character with a reference of its own gets the voice `original` in
`[actors]`, thus an actor directory, if its reference has at least `unique_min_seconds` (default 6; at most
`reference_seconds`). A character with a shorter reference keeps the voice of its race and sex, because a clone
of a short clip is weak. An entry in `[actors]` has priority, and `"original"` there has no minimum. NPCs with clips
and the same name, race and sex are copies of one character (`cloning::merge_copies`): their clips make one reference,
named after the first ID. Each copy keeps its actor directory, but the jobs have the same voice and cache key, so each
text is made once. A race from a mod without voice files gets no reference; the step stops and names it, as for a
missing voice.

The step gives clips to the service only if `VOICE_CLONING_CONSENT` is `yes` (`.env`). The voices of the game
belong to their voice actors and to the publisher of the game. The user decides if they have the right to clone
them. mwpipe distributes no clip and no audio.

### Later: voice conversion

Tamriel Rebuilt Voices uses two stages: a TTS makes the speech, and a voice conversion model (RVC models trained with
Applio) changes the speech to the voice of the NPC. mwpipe can support this as an optional second stage with its own
HTTP endpoint in `voices.toml`. The stage takes audio and a voice name, and returns audio. Tamriel Rebuilt Voices uses
edge-tts, a Microsoft online service with no official API. mwpipe does not support it.

### More servers

The servers share one queue of jobs. Each server gets `concurrency` workers; a free worker takes the next job.
Thus the work follows the speed of each server, and mwpipe needs no scheduler. Before the generation, mwpipe
asks each server for `/models`. A server that does not answer gets no workers (a warning). If a job fails, the
worker asks its server again: if the server does not answer now, the job goes back to the queue and the workers
of that server stop. A worker with an empty queue waits until the other workers finish, because a job can come
back. Each server has its own LocalAI voice profiles: `state/voice-profiles.json` maps the endpoint to the
profiles. An old file (one server, no endpoint) belongs to the first server.

LocalAI's own distributed modes do not replace this: P2P model split is only for llama.cpp and MLX, distributed
mode needs PostgreSQL and authentication, and the voice profiles are files of one instance, which other nodes
do not get.

## Cache

- Key: SHA-256 of the TTS model, voice and prepared text, and of `language` in `[tts]` if it is set. For the voice
  `original`, the voice part is the SHA-256 of the reference clip and its words. Thus the method does not change the key,
  and a new clip makes the lines again.
- Location: `<cache>/voices/<key>.mp3`. The cache is safe to delete.
- A manifest in `<state>/voices.json` connects each output path to its key.
  When the step runs again, it removes the output files that are no longer in the manifest.
- `voices forget` removes audio from the cache and gives the installed files the empty key in the manifest. The step
  keeps such a file while the plan has it and the cache has no audio for it.
- Thus a second run generates only new or changed lines. A different voice or model makes new keys.
- `voices export` writes the cache files of the manifest and `voices.toml` to a ZIP file. `voices import`
  puts them into the cache of another computer, then does the step without a TTS service: it places only
  the files that are in the cache. Thus one computer makes the voices and another computer plays them.

## Errors

- The service is not available: stop before generation and show the endpoint.
- One line fails: log it, continue, and report the failed lines at the end. The next run tries them again.
- The step never writes a partial MP3 file: it writes to a temporary file and renames it.

## Later: lines from the OpenMW log

When VoV finds no file for a line, it writes this line to `openmw.log`:

```
VoV: Missing Line at Vo\AIV\<race>\<sex>\<actor>\<faction>\<rank>\<info>.mp3
```

The path is the most specific path of the lookup, not one of the fallback paths. For a creature, it starts
with `creature\`. VoV writes nothing for lines that it ignores (the types `voice` and `journal`,
greetings-only mode, muted persuasion lines).

An option `--from-log PATH` reads these lines and adds them to the lines to generate:

- Get the race, sex, actor and info ID from the path. Ignore the faction and the rank.
- Get the text of the info ID from the extract (step 2 of the procedure).
- Select the target file and the voice with the usual rules (step 4). A file at `<race>/<sex>/<info>.mp3`
  is sufficient.
- Ignore an info ID that is not in the load order (an old log, or a different collection).

Thus the user plays the game, and the next run generates exactly the lines that the game could not play.
This also covers the lines whose speakers the step cannot find. The log file must be below a directory
that the container can read, for example `OPENMW_CONFIG_DIR`.

## Decisions for edge cases

The step covers the usual cases. It does not try to solve rare cases that are expensive to solve.

1. **Topic types.** The DIAL record has the dialogue type of each topic (0 topic, 1 voice, 2 greeting,
   3 persuasion, 4 journal). These map one-to-one to the OpenMW event types.
2. **Speakers that the step cannot find.** If the conditions that do not change in the game (actor, race, sex,
   faction, class) select no NPC or creature, the step skips the line. The report gives the number of
   skipped lines. If this number is large in a real collection, examine the problem again.
