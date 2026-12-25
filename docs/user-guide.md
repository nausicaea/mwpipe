# User guide

This guide gives the details of `run` and the settings that all commands use. The [README](../README.md) gives the
first installation. For all options, use `./mwpipe.sh --help` and `./mwpipe.sh run --help`.

- [Run mwpipe](#run-mwpipe)
- [Settings and keys](#settings-and-keys)
- [Directories](#directories)
- [Overrides](#overrides): change what a collection installs
- [Load order](#load-order)
- [openmw.cfg](#openmwcfg)
- [Texture report](#texture-report)
- [Tool configuration](#tool-configuration)
- [Run mwpipe outside Docker](#run-mwpipe-outside-docker)
- [Troubleshooting](#troubleshooting)

## Run mwpipe

`mwpipe.sh` runs `docker compose run --rm mwpipe` with your UID and GID. Compose pulls the release image that
`compose.yaml` gives. To build the image of a branch, see [CONTRIBUTING.md](../CONTRIBUTING.md).

- **In the background:** give `-d` (`--detach`) as the first argument, for example `./mwpipe.sh -d voices`. The
  container stays after the run, for its log (`docker logs`).
- **Output:** the reports (textures, voices) go to stdout as tables. The log, the errors and the progress bar go to
  stderr. Thus `./mwpipe.sh run --check-textures > report.txt` keeps only the reports.
- **JSON:** with `--json`, mwpipe writes the reports as one JSON object on stdout at the end of the command.
- **Global options:** `-v`, `--dry-run`, `--progress`, `--json`, `--show-modifications`, the paths and the key file can
  be before or after the command.

### Mods that are not on Nexus

mwpipe lists these mods at the end of the download step. To install them, do these steps:

1. Download the files by hand, and put them in the downloads cache. mwpipe finds the files by MD5, thus the file
   names can be different.
2. Run mwpipe again.

In Docker, the downloads cache is in a volume. To use a host directory, set `DOWNLOADS_DIR` in `.env` to a directory
below `$OPENMW_DATA_DIR`. Alternatively, copy the files into the volume with `docker cp`.

`./mwpipe.sh dedupe-downloads` removes identical files from the downloads cache. It keeps the shortest name.

## Settings and keys

In Docker, set the variables in `.env`. The comments in `.env.example` explain each one.

| What | How (the first match is used) |
| --- | --- |
| Collection | positional argument, `MWPIPE_COLLECTION`, last fetched collection |
| Paths | flags (`--data-dir`, `--openmw-cfg`, ...), then environment variables (see `./mwpipe.sh --help`) |
| Nexus API key | `--api-key-file`, `NEXUS_API_KEY_FILE`, Docker secret `/run/secrets/nexus_api_key`, `NEXUS_API_KEY`, `--api-key-stdin`, prompt |
| TTS API key (optional) | `TTS_API_KEY_FILE`, Docker secret `/run/secrets/tts_api_key`, `TTS_API_KEY` |
| Size limit of one archive or download | `--extract-limit GIB`, `MWPIPE_EXTRACT_LIMIT`, 10 GiB |

The Docker secrets are the files `secrets/nexus_api_key` and `secrets/tts_api_key`. `mwpipe.sh` makes empty files if
they do not exist. To use other files, set `NEXUS_API_KEY_SECRET` or `TTS_API_KEY_SECRET` in `.env`. No flag accepts a
key itself: this keeps the keys out of the shell history.

The container runs as your user, also with rootless Docker or Podman. To use different IDs, set `PUID` and `PGID` in
the environment. [SECURITY.md](../SECURITY.md) gives the other limits of the container.

## Directories

```text
$OPENMW_DATA_DIR/
  Morrowind/Data Files/                       base game (you supply this)
  ModData/<collection-name-slug>/NNN Name/    one folder for each mod
  Generated/                                  delta merge, groundcover, light fixes
  GeneratedVoices/<source>.voices/            voice files, one folder for each source plugin
```

| | Docker | Contents |
| --- | --- | --- |
| cache | volume `mwpipe_cache`, `/cache` | `downloads/`, `archives.json`, `md5-cache.json`, `plox/`, `scratch/`, `voices/`. You can safely delete it. |
| state | volume `mwpipe_state`, `/state` | `current.json`, `collections/`, `manifest.json`, `missing-textures.txt`, `backups/` (openmw.cfg), `builds/`, `voices.json`, `voice-profiles.json`, `voices-rate.json`. If you delete it, you must install the mods again. |
| TTS model | volume `mwpipe_tts-models` | The model of the [optional TTS server](voices-guide.md#the-tts-server-of-composeyaml). You can safely delete it. |
| config | `./config/`, mounted read-only on `/config` | `overrides.json`, `lumenaire.toml`, `voices.toml`. You edit these files. mwpipe never writes them. |

The volumes stay after a run. `docker compose down -v` deletes them.

mwpipe mounts `$OPENMW_DATA_DIR` and `$OPENMW_CONFIG_DIR` at the same location in the container as on the host. Thus
the paths in `openmw.cfg` are correct for OpenMW and for the tools. An install needs the extracted size of an archive
twice for a moment: in the cache and in `ModData`.

## Overrides

Use `config/overrides.json` for settings that a collection cannot express. The key of a mod is
`<modId>-<fileId>` (`<modId>` if the collection gives no file ID) or the name of the mod in the collection.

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

`skip` and `include` are true for `true`, a number that is not 0, or the text `"true"`, `"yes"` or `"1"`.
All other values are false.

mwpipe finds groundcover plugins (for example Remiros' Groundcover) in the installed mods and puts
them on `groundcover=` lines, not on `content=` lines. A groundcover plugin has only STAT and CELL
records, and each static uses a model in `meshes/grass/`. This is the rule that OpenMW uses. Use
`groundcover` for other plugins, for example plugins that you installed manually. To remove a found plugin, use `disable`.

## Load order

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

## openmw.cfg

mwpipe keeps all lines that it does not manage. It manages `data=`, `fallback-archive=`,
`content=` and `groundcover=`. It writes these keys as one block at the end of the file. Before it
writes the file, it makes a backup with a timestamp.

mwpipe adds each `fallback=` value that `openmw.cfg` does not have. It reads the values from the sections of your
`Morrowind.ini` that OpenMW uses. The values in `openmw.cfg` stay. If the launcher of OpenMW has already imported
`Morrowind.ini`, there is usually nothing to add. OpenMW ignores a name that it does not know, and writes
`Ignoring unknown fallback` to its log.

GOCoverify cannot read the OpenMW path token `?userdata?`. Thus mwpipe replaces this token in
`data=`, `data-local=` and `config=` with an absolute path. This path is the `user-data=` value of
`openmw.cfg`, or `OPENMW_DATA_DIR` if there is no `user-data=` line.

## Texture report

With `--check-textures`, the textures step scans the meshes that have priority in the data order. It reports the
textures that these meshes use and that no data folder or BSA provides, for each mod:

```text
textures: the missing textures for each mod
mod            missing  examples
000 Facelift         4  bh/bh_fp_hair, tx_a, tx_b, ...
```

The full list (texture, mod, mesh) is in `missing-textures.txt` in the state directory. With `--json`, the field
`textures` has `meshes` (the number of scanned meshes), `missing` (the number of missing textures), `mods` (a list:
`mod` and all its `textures`) and `list` (the path of the full list, or null).

## Tool configuration

| Setting | Effect |
| --- | --- |
| `GOCOVERIFY_ARGS`, `LUMENAIRE_ARGS` | Add flags to the tool, for example `LUMENAIRE_ARGS="--negative-lights preserve"`. |
| `--enlightened-flames` | Do the Lumenaire candle conversion. This needs the Enlightened Flames textures. |
| `RAYON_NUM_THREADS=1` | Decrease the memory use of delta_plugin. |
| `--delta-skip` | Set the record types that delta_plugin does not merge (default `Cell,Dialogue,DialogueInfo`). |

In Docker, set the environment variables of this table in `.env`. If a quotation mark in `GOCOVERIFY_ARGS` or
`LUMENAIRE_ARGS` has no partner, the step stops with an error. The tool versions are build arguments in the `Dockerfile`
(see [Dependency updates](../CONTRIBUTING.md#dependency-updates)).

The light settings are in `config/lumenaire.toml`. Without this file, the packaged defaults apply.

## Run mwpipe outside Docker

Install mwpipe with `cargo install --path .`. You must also install the external tools. The directories are specific to
the user:

- Linux: `~/.cache/mwpipe`, `~/.local/state/mwpipe`, `~/.config/mwpipe`
- macOS: `~/Library/Caches/mwpipe` and `~/Library/Application Support/mwpipe`

To change them, use `--cache-dir`, `--state-dir`, `--config-dir` or the `MWPIPE_*_DIR` variables.

mwpipe extracts archives with `7zz` or `7z` (7-Zip 21 or later), or with bsdtar. bsdtar cannot extract solid RAR
archives. mwpipe does not use p7zip (see [SECURITY.md](../SECURITY.md)).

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
| `mwpipe cannot read the archive ..., thus it ignores all files in it` | A BSA is damaged, or it is not a BSA of Morrowind. | For an archive of the game, repair the game files. For an archive of a mod, tell the author of the mod. |
| `the archive ... is damaged, thus mwpipe does not use it in openmw.cfg` | A BSA is damaged, or it is not an archive that OpenMW can read. OpenMW does not show the files in it. If a different data folder has a BSA with the same name, mwpipe does not use that BSA. | Correct the archive as in the row above. Then run mwpipe again with the `configure` step and the steps after it. |
| `The FOMOD installer produced no files` | The recorded choices select no files. | Examine the choices. For `build-collection`, add `+` lines. |
| `plox_rules ignored` | `--sort auto` keeps the load order of the collection. | Use `--sort plox` to apply the rules. |
| `unsupported OpenMW path token in "?userdata?..."` | GOCoverify cannot read the token, and the mwpipe version is older than this fix. | Update mwpipe. Alternatively, replace `?userdata?` in `openmw.cfg` with the absolute path of the OpenMW user data directory. |
| `delta_plugin` runs out of memory | The merge needs much memory. | Set `RAYON_NUM_THREADS=1`. |
| mwpipe installs all mods again after an update from the first layout (`Downloads/` and `.mwpipe/` in the data directory) | The state is in a different place now. | Set `DOWNLOADS_DIR` to the old `Downloads` folder, copy `mwpipe-overrides.json` to `config/overrides.json` (and your `lumenaire.toml` to `config/`), and delete `.mwpipe/`. mwpipe extracts the mods one more time. |

To see more detail, add `-v`.
