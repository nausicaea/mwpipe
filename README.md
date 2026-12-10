# mwpipe

mwpipe installs a Nexus Mods collection for OpenMW. It then runs the usual post-processing tools.
Everything runs in Docker. The host needs Docker only.

> [!NOTE]
> **Claude wrote this project almost entirely.** Claude is an AI model from Anthropic. Claude wrote
> almost all of the code, the tests, the Docker files and the documentation in Claude Code
> sessions. A human gave the requirements, examined the results and merged the changes.
>
> - Model: Claude Opus 5.5 (`claude-opus-5-5`), through Claude Code
> - Development time: 2026-11-20 to 2026-11-27

```
collection URL / nxm link
  -> fetch        get collection.json from Nexus (GraphQL v2) on every run
  -> download     get the mod archives through the Nexus API v3 (Premium is necessary)
  -> install      extract to ModData/<collection-name-slug>/ and apply the FOMOD choices
  -> configure    write openmw.cfg: data=, fallback-archive=, content=, groundcover=, fallback=
  -> clean        run tes3cmd clean (optional: --clean)
  -> sort         keep the load order of the collection (use plox only when necessary)
  -> delta        run delta_plugin merge  -> Generated/delta-merged.omwaddon
  -> groundcover  run GOCoverify          -> Generated/
  -> lightfix     run Lumenaire           -> Generated/Lumenaire.omwaddon
  -> textures     report textures that meshes use and nothing provides (optional: --check-textures)
```

After `run`, the separate command `voices` makes Voices of Vvardenfell files -> `GeneratedVoices/` (optional,
see [Voices](#voices-optional)).

You can safely run every step again:

- mwpipe verifies the archives by MD5 and keeps them in a cache.
- mwpipe extracts a mod again only when its archive or its install choices change.
- mwpipe removes the generated plugins from openmw.cfg before the tools run again.

## Setup

```sh
cp .env.example .env              # set OPENMW_DATA_DIR and OPENMW_CONFIG_DIR
mkdir -p secrets && (umask 077; printf %s 'YOUR_NEXUS_API_KEY' > secrets/nexus_api_key)
```

Put the base game in `$OPENMW_DATA_DIR/Morrowind/Data Files`. Alternatively, set
`MORROWIND_DATA_FILES` to the folder that contains `Morrowind.esm` (for example, the `data` folder
of a GOG install). Put `Morrowind.ini` next to that folder, or set `MORROWIND_INI`. mwpipe mounts
both read-only in Docker.

## Usage

```sh
./mwpipe.sh run https://www.nexusmods.com/games/morrowind/collections/8euesh
./mwpipe.sh run                       # run again with the last fetched collection
./mwpipe.sh run --steps configure,sort,delta
./mwpipe.sh postprocess               # sort, delta, groundcover, lightfix only
./mwpipe.sh --dry-run run             # show the openmw.cfg that mwpipe would write
```

`mwpipe.sh` runs `docker compose run --rm --build mwpipe` with your UID and GID.
To pull a prebuilt image, set `MWPIPE_IMAGE=ghcr.io/<owner>/mwpipe:latest` in `.env`.
For all options, see `./mwpipe.sh --help` and `./mwpipe.sh run --help`.

Nexus Premium is necessary. Some mods are not hosted on Nexus. mwpipe lists these mods at the
end of the download step. To install them, do these steps:

1. Put the files in the downloads cache. The file names can be different. mwpipe matches the files by MD5.
2. Run mwpipe again.

In Docker, you can set `DOWNLOADS_DIR` in `.env` to a host directory below `$OPENMW_DATA_DIR`.
Alternatively, copy the files into the volume with `docker cp`.

### Build a collection from a mod list

The `build-collection` command changes a list of mod URLs into a draft collection on your Nexus account.

```sh
./mwpipe.sh build-collection - --name "My Morrowind list" < modlist.txt
./mwpipe.sh build-collection "$OPENMW_DATA_DIR/modlist.txt" --no-upload \
    --output-dir "$OPENMW_DATA_DIR/collection-out"                 # build and examine only (or --dry-run)
./mwpipe.sh build-collection modlist.txt --collection qheyjt      # new revision (slug, slug@rev, URL or ID)
```

`modlist.txt` has one URL on each line. A `#` starts a comment. Put the file below
`$OPENMW_DATA_DIR`, or send it on stdin.

| Line | Meaning |
| --- | --- |
| Nexus mod page or `nxm://` link | Use the primary file of the mod. To select a file, add `?file_id=N`. If you want more than one file of a mod, add one such line for each file. Put the lines in load order. |
| other `https://` URL | Direct download (version `unknown`). |
| `+ <mod url> \| 00 Core` | Install only this archive folder. Add one line for each folder. The folder name is not case-sensitive. If you add no such line, mwpipe installs all candidate folders. |
| `+ <mod url> \| Step > Group > Option` | Select an option of the FOMOD installer of the mod. The names must be the same as in `fomod/ModuleConfig.xml`. mwpipe stores the option as the `choices` of the mod. |
| `- plugin.esp` | Remove the plugin from the load order. Use this for either/or plugins. plox reports these plugins as `[CONFLICT]`. |
| `! first.esm < second.esm` | plox order rule: first.esm loads before second.esm. |

You can put `+` and `-` lines anywhere in the list.

`build-collection` writes to the log what each FOMOD and each multi-folder archive offers.
It also writes the `+` line that you can use. A FOMOD step can be hidden by an earlier choice.
Such a step appears only after you make that choice. Then you must run the command again.

The command does these steps:

1. It downloads every archive.
2. It installs the archives into a scratch setup. It does not change your `openmw.cfg`.
3. It sorts the plugins with plox.

The collection keeps the order of your list for the data directories. The load order of the
collection is the plox result. mwpipe uploads the bundle as a **draft** revision. The bundle is
`collection.json` and `loadOrder` in a `.7z` file. Publish the draft revision on the website.

#### Test a mod list without Nexus Collections

With `--install`, mwpipe does not upload. It installs the built `collection.json` into your setup
with the steps of `run`: download, install, configure, sort, delta, groundcover and lightfix.

```sh
./mwpipe.sh build-collection modlist.txt --name "My Morrowind list" --install
./mwpipe.sh build-collection modlist.txt --name "My Morrowind list" --install --clean --check-textures
```

- The mods go into `ModData/<name-slug>/`. mwpipe writes `openmw.cfg` (with a backup).
- The load order is the plox result of the build. `--sort` and the other `run` options apply.
- `config/overrides.json` applies, as with `run`.
- The built collection becomes the current collection. Thus `./mwpipe.sh run` without a collection
  installs it again. To go back to a Nexus collection, give its URL to `run`.

mwpipe writes the inspection files to `--output-dir`. These files are `collection.json`,
`collection-data.json`, the bundle and `load-order.txt`. The default directory is in the state
volume. The host cannot browse this volume. Use a directory below `$OPENMW_DATA_DIR` instead.

Limits:

- Premium is necessary.
- The bundle must be smaller than 100 MiB.
- FOMOD installers use their defaults, unless you select options with `+` lines.
- mwpipe stores the folder selections as an `mwpipe` key in `collection.json`.
  `mwpipe run` uses these selections again. `mods.<key>.data` in `overrides.json` has priority.
  Vortex ignores the selections.
- `--collection` (alias: `--collection-id`) takes the numeric ID, the slug (`qheyjt`), the slug and a
  revision (`qheyjt@1`) or the collection URL. mwpipe finds the numeric ID and the name of the
  collection from the slug. The upload always adds a new revision; the revision that you give only
  selects which revision mwpipe looks up. You must own the collection.
- With a numeric ID, mwpipe uses the name of the collection again. If the API does not report the name,
  use `--name` one time. mwpipe then remembers the name.

mwpipe indexes the archives in the cache by mod ID and file ID. The index is `archives.json`.
If the index is lost, mwpipe adopts the files in `downloads/` by name and size.
`mwpipe dedupe-downloads [--dry-run]` removes byte-identical duplicates. It keeps the shortest name.

### Nexus APIs

| Call | API |
| --- | --- |
| collection revision and archive link | GraphQL v2 (v3 cannot read collections) |
| download links | REST v3 `mod-file-versions/{id}/download-link` (Experimental) |
| mod name, version, primary file | REST v3 `mods/{id}`, `mod-file-versions/{id}` |
| upload and create a collection | REST v3 `uploads`, `collections` |
| Premium check, download fallback | REST v1 (fallback on v3 404, 410 or 5xx) |

mwpipe verifies downloads by MD5 only. Manifests can use camelCase keys (`modId`) or snake_case
keys (`mod_id`).

### Load order

By default (`--sort auto`), mwpipe uses the load order of the collection without changes.
mwpipe runs plox only in these cases:

- The collection has no load order.
- `extra_content` adds plugins that have no position.

`--sort plox` always sorts with the mlox rules. `--sort collection` never sorts.
The generated plugins are always last.

plox uses the mlox rules of a pinned commit of
[DanaePlays/mlox-rules](https://github.com/DanaePlays/mlox-rules) (`data/mlox-rules.txt`), not the newest
rules. mwpipe downloads `mlox_base.txt` and `mlox_user.txt` of this commit into the cache, verifies their
SHA-256 and runs plox with `--no-download`. The log shows the rules that plox uses, for example
`plox uses the mlox rules of 2026-07-19: https://github.com/DanaePlays/mlox-rules/tree/<commit>`. A new
version of mwpipe can have newer rules, and then the result of `--sort plox` can change.

To put a plugin in a specified position, add mlox rules as strings under `plox_rules` in
`config/overrides.json`. The rules are `[Order]`, `[NearStart]` and `[NearEnd]`. The rules apply
with `--sort plox`. They always apply in `build-collection`. `--sort auto` ignores the rules and
shows a warning. The base masters stay first, unless the load order of the collection says
differently.

## Input and secrets

| What | How (the first match is used) |
| --- | --- |
| Nexus API key | `--api-key-file`, `NEXUS_API_KEY_FILE`, Docker secret `/run/secrets/nexus_api_key`, `NEXUS_API_KEY`, `--api-key-stdin`, prompt |
| TTS API key (voices step, optional) | `TTS_API_KEY_FILE`, Docker secret `/run/secrets/tts_api_key`, `TTS_API_KEY`. No key is not an error. |
| Consent to clone the game voices (voices step) | `VOICE_CLONING_CONSENT=yes` in `.env`. Without it, the voice `original` stops the step. |
| Collection | positional argument, `MWPIPE_COLLECTION`, last fetched collection |
| Paths | flags (`--data-dir`, `--openmw-cfg`, ...) have priority over environment variables (`OPENMW_DATA_DIR`, `OPENMW_CONFIG_DIR`, `OPENMW_CONFIG`, `MORROWIND_DATA_FILES`, `MODS_DIR`, `GENERATED_DIR`, `DOWNLOADS_DIR`, `MWPIPE_CACHE_DIR`, `MWPIPE_STATE_DIR`, `MWPIPE_CONFIG_DIR`) |

No flag accepts a key itself. This keeps the keys out of the shell history. mwpipe sends the Nexus key
only to `api.nexusmods.com`, and the TTS key only to the endpoint in `voices.toml`. `mwpipe.sh` makes
empty secret files (`secrets/nexus_api_key`, `secrets/tts_api_key`) if they do not exist. To use other files,
set `NEXUS_API_KEY_SECRET` or `TTS_API_KEY_SECRET` in `.env`.

The container has these security limits:

- It runs as your user. With rootful Docker, `mwpipe.sh` uses your UID and GID. With rootless
  Docker or rootless Podman, it uses container UID 0, because that UID is your host user (all
  other container UIDs are subordinate IDs from `/etc/subuid`). To use different IDs, set `PUID`
  and `PGID` in the environment.
- Its root filesystem is read-only.
- It has no capabilities.
- Only the mounted folders are writable.

Archive contents and `collection.json` are not trusted. mwpipe removes symlinks. The install stops
if one of these paths tries to leave its folder:

- an archive entry
- a FOMOD source or destination
- a replicate-mode path
- a bundled file name
- a data folder of a mod (`+` lines and the `mwpipe` key of `collection.json`)

The extracted size of one archive has a limit of 10 GiB. A FOMOD install has the same limit. To
change the limit, use `--extract-limit GIB` or set `MWPIPE_EXTRACT_LIMIT` in `.env`. For a moment,
an install needs this space twice: in the cache volume and in `ModData`. The same limit applies to
the size of one download. A download also stops when it gets no data for 120 seconds.

The Dockerfile pins each tool: delta_plugin and plox by git commit, GOCoverify and Lumenaire by the
SHA-256 of each zip, and 7-Zip by the SHA-256 of each release file. Renovate updates the tags and the
commits. When Renovate changes the version of GOCoverify, Lumenaire or 7-Zip, the `renovate-hashes` workflow adds a commit with the new SHA-256
values to the Renovate branch and starts the Docker build. The workflow changes only the values of a
tool whose version changed. If the zip of an unchanged version changes, the build stops. To get the
values of GOCoverify and Lumenaire by hand, run `docker/fetch-gitlab-tool.sh --print-sha256 NAME VERSION`. Renovate
also updates the commit of the mlox rules in `data/mlox-rules.txt`. The same workflow then sets the date
and the SHA-256 values of the rules files.

mwpipe follows a redirect only to HTTPS. It does not send the key again after a redirect to a
different host. Error messages and log messages do not show the query of a URL, because the query of a
download link can contain a token.

tes3cmd (`--clean`) gets each plugin name after `--`, so a name that starts with `-` is not an option.
mwpipe does not clean a plugin with `*` or `?` in its name, because tes3cmd reads such a name as a
pattern. mwpipe does not write a file name with a line break into `openmw.cfg`.

mwpipe extracts archives with 7-Zip. It uses `7zz` (the official build) before `7z`. The Docker image has the
official 7-Zip, pinned by SHA-256. This 7-Zip can also extract RAR archives. The Alpine package cannot.
Outside Docker, mwpipe does not use p7zip, because p7zip can write through a symlink in an archive.
It uses bsdtar instead. bsdtar cannot extract solid RAR archives. For these, install 7-Zip 21 or later.

mwpipe mounts the paths at the same location inside the container as on the host. Because of this,
the paths in `openmw.cfg` are correct for OpenMW and for the tools.

## Voices (optional)

The command `voices` makes voice files for the dialogue lines that have none. Kezyma's
[Voices of Vvardenfell](https://www.nexusmods.com/morrowind/mods/52279) (VoV) plays them.
mwpipe distributes no audio and no voices: your own TTS service makes the files on your computer.

Requirements:

- OpenMW 0.51 or later, and VoV in the collection (with `Voices of Vvardenfell.omwscripts` in the load order).
  Without VoV, the step stops with an error.
- A TTS server with the OpenAI-compatible endpoint `POST /v1/audio/speech` that can send MP3
  (`response_format: "mp3"`), for example LocalAI,
  TTS-WebUI, Kokoro-FastAPI or OpenVINO Model Server.
- `config/voices.toml`: the endpoint, and a voice for each race and sex (or a `default` voice). A voice is
  `original` (see [Original voices](#original-voices)) or a voice that your server knows. The step makes one
  line alone first (an error of the server then stops the step at once), then one line for each voice. If the server rejects a voice, the step stops and shows the entries of
  `voices.toml` that use it.
- If the server needs a key, put it in `secrets/tts_api_key` (the Docker secret `tts_api_key`, see
  [Input and secrets](#input-and-secrets)). Do not put the key in `voices.toml`. For more servers, see
  [More TTS servers](#more-tts-servers). LocalAI reads its own keys
  only from `LOCALAI_API_KEY` (or `--api-keys`). The example `localai` service has no key and publishes no
  port: only the containers of the compose project can reach it.

```sh
docker compose --profile tts up -d localai       # optional: the example LocalAI service
./mwpipe.sh --dry-run voices                     # count the lines and characters, make nothing
./mwpipe.sh voices                               # make the files (the same as 'voices generate')
./mwpipe.sh voices --progress                    # ... with a progress bar
```

Up to mwpipe 1.6, the step was a part of `run` (`run --voices`, `run --steps voices`), and the transfer
commands were `export-voices` and `import-voices`. These forms still work, but they log a warning. A later
version removes them.

The step does these things:

1. It reads the dialogue lines, NPCs and creatures of the load order.
2. It finds the speakers of each line. For each speaker, it finds the file that VoV plays (the same lookup order as VoV).
   Files in BSAs count too, thus the step keeps the lines of voice packs such as Tamriel Rebuilt Voices.
3. It makes one file for each race and sex that has no file: `Sound/Vo/AIV/<race>/<sex>/<info id>.mp3`.
   An NPC in `[actors]` gets its own file. It also makes again the lines whose text a mod changed.
4. It writes the MP3 files of the server to `GeneratedVoices/`, the last `data=` entry. OpenMW plays MP3 files
   with all sample rates and bit rates. A line fails if the server sends a different format.

The step keeps the audio in the cache, thus a second run sends only new or changed lines.
With `--progress`, the step shows a progress bar while it makes the audio: the number of texts, the rate and the
time that is left. The bar shows only on a terminal. If you also send the output to a file (for example with
`tee`), the file gets the bar updates too. Without the bar, the log gives the count after each 100 texts.
For a test run, set `limit` in `[lines]` (for example `limit = 50`): the step then makes at most that many
texts, with one line of each voice first. The next run continues from the cache.

The step takes a long time: a complete Morrowind collection has more than 50,000 texts, and a TTS model that
clones voices can need many seconds for one text. Thus the defaults of `voices.toml` make a short first run:

- `greetings_only = true` in `[lines]`: only the greetings. VoV's greetings-only mode needs no more. Set `false`
  to make all lines.
- `player_ranks = false` in `[lines]`: no files for each rank of the player (see below).
- `model = "omnivoice-cpp-hq"` in `[tts]`: OmniVoice HQ, the model that gave the closest voices in listening
  tests (Dark Elf and Khajiit men). It needs about 13 s for one line on an AMD RX 6600 (Vulkan) and about 32 s on
  an Apple M4. `qwen3-tts-llamacpp` (Qwen3-TTS) needs 3 to 5 s, but its voices are less close.
- `reference_seconds = 12` in `[cloning]`: the clip of a cloned voice (see below). A shorter clip makes each line
  faster; in blind tests, 20 seconds did not sound better.
- `concurrency = 1` in `[tts]`: LocalAI makes the requests for one model one after the other. More requests at
  the same time do not make the step faster there.

A change of `model` makes all files again, because the model is part of the cache key.

### More TTS servers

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
whose speaker it cannot find. It removes `%PCName` from the text. It replaces `%Name`, `%Race`, `%Class`,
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
The design is in [docs/design/voices.md](docs/design/voices.md).

### Original voices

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
   - `directory`: `<name>.wav` and `<name>.txt` in a folder that the server reads. `compose.yaml` mounts
     `TTS_REFERENCE_DIR` (default `./references`) at `/references`. Give your server the same folder.
   - `inline`: the clip in each speech request, in JSON fields that you set in `[cloning.fields]`.

With `unique_actors = true`, each character with voice files of its own (for example Vivec or Dagoth Ur)
gets its own voice and its own actor directory. A clone of a short clip is weak: a character with less than
`unique_min_seconds` (default 10) of usable voice files keeps the voice of its race and sex. An entry in
`[actors]` replaces that voice; `"original"` there has no minimum. A race from a
mod with no voice files needs a voice of your server in `[voices]`; the step stops and names it.

In blind listening tests with OmniVoice HQ and eight voices, the automatic clip did well: it was better than
clips of other lines that rules picked, and 12 seconds of it sounded the same as 20 seconds. Each line takes about
a third less time with 12 seconds. If a voice sounds wrong to you, pick its lines yourself in
`[cloning.references]`: the name of the reference ("race/sex", or the actor ID of a character) and the sound
files of voiced lines of the game, relative to `Sound`. For example, these lines gave a rougher Dark Elf voice
and a more Khajiit-like voice than the automatic clip, in a listening test that was not blind:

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

### Move the voices to another computer

You can make the voices on one computer (for example, a computer with a GPU for the TTS model) and play on
a different computer. `voices export` writes the audio of the last `voices` run to a ZIP file.
`voices import` puts that audio into the cache of the other computer, then puts the files into
`GeneratedVoices/` and adds it to `openmw.cfg`, as the voices step does. The import does not use a TTS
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

## Layout
## Layout

```
$OPENMW_DATA_DIR/
  Morrowind/Data Files/        base game (you supply this)
  ModData/<collection-name-slug>/NNN Name/     one folder for each mod
  Generated/                   delta merge, groundcover, light fixes
  GeneratedVoices/             voice files of the voices step (last data= entry, if it exists)
```

| | Where | Contents |
| --- | --- | --- |
| cache | volume `mwpipe_cache`, `/cache` | `downloads/`, `archives.json`, `md5-cache.json`, `plox/`, `scratch/`, `voices/`. You can safely delete it. |
| state | volume `mwpipe_state`, `/state` | `current.json`, `collections/`, `manifest.json`, `missing-textures.txt`, `backups/` (openmw.cfg), `builds/`, `voices.json`, `voice-profiles.json`. If you delete it, you must install the mods again. |
| config | `./config/overrides.json`, `./config/lumenaire.toml`, `./config/voices.toml`, mounted read-only on `/config` | You edit these files. mwpipe never writes them. Without `lumenaire.toml`, the packaged defaults apply. |

The volumes stay after `run --rm`. `docker compose down -v` deletes them.

Outside Docker (`cargo install --path .`), the directories are specific to the user:

- Linux: `~/.cache/mwpipe`, `~/.local/state/mwpipe`, `~/.config/mwpipe`
- macOS: `~/Library/Caches/mwpipe` and `~/Library/Application Support/mwpipe`

To change them, use `--cache-dir`, `--state-dir`, `--config-dir` or the `MWPIPE_*_DIR` variables.

### Upgrade from the first layout

The first layout used `Downloads/`, `.mwpipe/` and `mwpipe-overrides.json` in the data directory.
To upgrade, do these steps:

1. Set `DOWNLOADS_DIR` to the old `Downloads` folder.
2. Copy the overrides file to `config/`. If you edited `lumenaire.toml`, copy it also.
3. Delete `.mwpipe/`.

mwpipe extracts the mods again one time.

### openmw.cfg

mwpipe keeps all lines that it does not manage. It manages `data=`, `fallback-archive=`,
`content=` and `groundcover=`. It writes these keys as one block at the end of the file. Before it
writes the file, it makes a backup with a timestamp. If there are no `fallback=` lines, mwpipe
imports them from `Morrowind.ini`. This is the same as `openmw-iniimporter`.

GOCoverify cannot read the OpenMW path token `?userdata?`. Thus mwpipe replaces this token in
`data=`, `data-local=` and `config=` with an absolute path. This path is the `user-data=` value of
`openmw.cfg`, or `OPENMW_DATA_DIR` if there is no `user-data=` line.

## Troubleshooting

| Message or symptom | Cause | Action |
| --- | --- | --- |
| `Create .env first` | `mwpipe.sh` cannot find `.env`. | Run `cp .env.example .env` and set the two directories. |
| `No Nexus API key` | No key source has a key. | Put the key in `secrets/nexus_api_key`. Alternatively, use `--api-key-stdin`, or run with a terminal so that mwpipe can ask for the key. |
| `Nexus rejected the API key (401)` | The key is wrong or expired. | Make a new key on the Nexus website. Replace the old key. |
| `Nexus refused the request (403)` | The account is not Premium, or the file is quarantined. | Check the Premium status of the account. Check the mod page for the file. |
| `The Nexus rate limit is exceeded` | There are too many requests. | Wait. Then run the command again. The cache keeps the finished downloads. |
| `MD5 mismatch` | The download is corrupted, or the file changed upstream. | Run the command again. If the error stays, delete the file from the downloads cache. |
| `These mods are not hosted on Nexus` | The collection has mods from other sites. | Download the files by hand. Put them in the downloads cache. Run the command again. |
| `Archive entry leaves the extraction directory` | An archive tries to write outside its folder. | Do not use this archive. mwpipe stopped the install on purpose. |
| `The FOMOD installer produced no files` | The recorded choices select no files. | Examine the choices. For `build-collection`, add `+` lines. |
| `plox_rules ignored` | `--sort auto` keeps the load order of the collection. | Use `--sort plox` to apply the rules. |
| `unsupported OpenMW path token in "?userdata?..."` | GOCoverify cannot read the token, and the mwpipe version is older than this fix. | Update mwpipe. Alternatively, replace `?userdata?` in `openmw.cfg` with the absolute path of the OpenMW user data directory. |
| `delta_plugin` runs out of memory | The merge needs much memory. | Set `RAYON_NUM_THREADS=1`. |

To see more detail, add `-v`, for example `./mwpipe.sh -v run` or `./mwpipe.sh run -v`. The options of
`mwpipe` itself (`-v`, `--dry-run`, `--progress`, the paths and the key file) can be before or after the command.

## Overrides

Use `config/overrides.json` for settings that a collection cannot express. The key of a mod is
`<modId>-<fileId>` or the name of the mod in the collection.

```json
{
  "mods": {
    "12345-67890": { "data": ["00 Core", "02 Patch for X"] },
    "Some Mod":    { "skip": true },
    "Optional Mod": { "include": true }
  },
  "fallback":      { "Fonts_Font_0": "pelagiad" },
  "groundcover":   ["Vurts Groundcover - Reeds.esp"],
  "disable":       ["Unwanted.esp"],
  "plox_rules":    ["[Order]\nDistant_Seafloor_2.00.esm\nBloodmoon.esm"],
  "extra_content": ["MyPatch.esp"],
  "extra_data":    ["/path/to/a/manually/installed/mod"]
}
```

mwpipe finds groundcover plugins (for example Remiros' Groundcover) in the installed mods and puts
them on `groundcover=` lines, not on `content=` lines. A groundcover plugin has only STAT and CELL
records, and each static uses a model in `meshes/grass/`. This is the rule that OpenMW uses. Use
`groundcover` for other plugins, for example plugins that you installed manually. To remove a found plugin, use `disable`.

## Tool configuration

| Setting | Effect |
| --- | --- |
| `GOCOVERIFY_ARGS`, `LUMENAIRE_ARGS` | Add flags to the tool, for example `LUMENAIRE_ARGS="--negative-lights preserve"`. |
| `--enlightened-flames` | Do the Lumenaire candle conversion. This needs the Enlightened Flames textures. |
| `RAYON_NUM_THREADS=1` | Decrease the memory use of delta_plugin. |
| `--delta-skip` | Set the record types that delta_plugin does not merge (default `Cell,Dialogue,DialogueInfo`). |
| build args `*_VERSION`, `TES3CMD_COMMIT` | Set the tool versions. Renovate maintains them. |
| build args `GOCOVERIFY_SHA256`, `LUMENAIRE_SHA256` | Pin the Go tools to an exact build. |

The light settings are in `config/lumenaire.toml`.

## Development

To contribute, read [CONTRIBUTING.md](CONTRIBUTING.md). Coding agents also read [AGENTS.md](AGENTS.md).
To report a vulnerability, read [SECURITY.md](SECURITY.md).
The design decisions and their reasons are in [docs/adr/](docs/adr/README.md), one record for each decision.

mwpipe is a Rust program. `rust-toolchain.toml` pins the Rust version of CI and of the Docker build, and
rustup installs it automatically. The Docker image contains a static musl binary.
The Docker build keeps the compiled dependencies in a BuildKit cache, so a change in `src/` compiles
only mwpipe. `docker builder prune` deletes this cache.

```sh
cargo install --path .                      # installs mwpipe in ~/.cargo/bin
cargo test                                  # offline
cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

Code map (`src/`):

| File | Contents |
| --- | --- |
| `main.rs` | the binary: arguments; it declares the modules |
| `settings.rs` | paths and secrets |
| `nexus/` | Nexus API (`http.rs`: requests, redirects, downloads) |
| `modlist.rs`, `publish/` | change a mod list to a collection (`resolve.rs`, `manifest.rs`) |
| `archives.rs` | extraction |
| `install.rs` | detection of data folders |
| `fomod.rs` | FOMOD |
| `collection.rs` | collection.json and mod order |
| `openmw_cfg.rs` | config file |
| `textures.rs` | missing texture report |
| `tes3.rs` | reader for TES3 plugins (records and sub-records) |
| `bsa.rs` | reader for TES3 BSA archives (file names and contents) |
| `voices/` | voices step: dialogue records (`records.rs`), plan (`mod.rs`), text (`text.rs`), TTS and output (`generate.rs`), `voices.toml` (`config.rs`), the voice `original` (`cloning.rs`, `audio.rs`), export and import (`transfer.rs`) |
| `tools.rs` | external tools |
| `pipeline/` | fetch, download and install (`steps.rs`), the openmw.cfg and tool steps (`openmw.rs`), plugin files (`plugins.rs`), the voices step (`voices.rs`) |
| `downloads.rs` | the downloads cache: MD5 values and duplicates |
| `json.rs` | serde helpers for JSON with mixed types |
| `util/` | shared helpers: one file for each concern (errors, logging, paths, files, JSON files, URLs) |

The unit tests are next to the code (in a module folder: `tests.rs`). `tests/scripts.rs` tests the shell scripts, the workflows and the
container settings. `tests/architecture.rs` tests the dependencies between the modules (ADR 0009). The built-in Lumenaire defaults and the fallback key list are in `data/`.

## Dependency updates and releases

The external versions are in annotated `ARG` lines in the `Dockerfile`. Renovate updates them
(`renovate.json5`, `config:best-practices`). Renovate also updates the Rust version in `rust-toolchain.toml`
and the crates in `Cargo.toml` and `Cargo.lock`. `tes3cmd` is pinned to a `master` commit. The Alpine
packages are not pinned on purpose. The digest of the base image changes them.

`.github/workflows/docker.yml` does these tasks:

- It runs the tests and `cargo audit` (RustSec advisories).
- It builds for linux/amd64 and linux/arm64.
- On a push to `main` and on `vX.Y.Z` tags, it publishes a multi-arch image to
  `ghcr.io/<owner>/<repo>` with provenance attestation.
- On `vX.Y.Z` tags, it signs the image with [cosign](https://github.com/sigstore/cosign)
  (keyless, Sigstore). Images from `main` are not signed.

A pull request only builds the image.

To verify the signature of a release image, use this command:

```sh
cosign verify ghcr.io/<owner>/mwpipe:X.Y.Z \
  --certificate-identity https://github.com/<owner>/mwpipe/.github/workflows/docker.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

To verify the provenance attestation, use `gh attestation verify oci://ghcr.io/<owner>/mwpipe:X.Y.Z --repo <owner>/mwpipe`.

## License

This project is in the public domain. You can copy, change, publish, use, sell and distribute
it for all purposes, with no conditions. For the full text, see [`LICENSE`](LICENSE)
([The Unlicense](https://unlicense.org/)).
