# mwpipe

mwpipe installs a Nexus Mods collection for OpenMW. It then runs the usual post-processing tools.
Everything runs in Docker. The host needs Docker only.

> [!NOTE]
> **Claude wrote this project almost entirely.** Claude is an AI model from Anthropic. Claude wrote
> almost all of the code, the tests, the Docker files and the documentation in Claude Code
> sessions. A human gave the requirements, examined the results and merged the changes.
>
> - Models: Claude Sonnet 5.5, Claude Opus 5.5 and later models, through Claude Code
> - Development time: since 2026-11-20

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

You can safely run every step again. mwpipe keeps the archives in a cache, and extracts a mod again only when its
archive or its install choices change.

Two more commands use the same parts:

- `voices` makes voice files for the dialogue lines that have none, with your own text-to-speech (TTS) server.
  Filters select a part of the files, to make them, to listen to them (`voices preview`) or to make them again
  (`voices forget`).
- `build-collection` makes a Nexus collection from a list of mod URLs.

## Quick start

You need Docker with Compose, the game files of Morrowind, and a Nexus Mods account with **Premium**.

1. Make the settings file, and set `OPENMW_DATA_DIR` and `OPENMW_CONFIG_DIR` in it:

   ```sh
   cp .env.example .env
   ```

2. Put your Nexus API key in a file:

   ```sh
   mkdir -p secrets && (umask 077; printf %s 'YOUR_NEXUS_API_KEY' > secrets/nexus_api_key)
   ```

3. Put the base game in `$OPENMW_DATA_DIR/Morrowind/Data Files`, with `Morrowind.ini` in `Morrowind/`. For a game in
   a different folder (for example a GOG install), set `MORROWIND_DATA_FILES` in `.env`.
4. Install a collection:

   ```sh
   ./mwpipe.sh run https://www.nexusmods.com/games/morrowind/collections/8euesh
   ```

Other commands that you use frequently:

```sh
./mwpipe.sh run                              # run again with the last fetched collection
./mwpipe.sh run --steps configure,sort,delta # run only some steps
./mwpipe.sh postprocess                      # run only sort, delta, groundcover and lightfix
./mwpipe.sh --dry-run run                    # show the openmw.cfg that mwpipe would write
./mwpipe.sh run --help                       # show all options of a command
```

If a command fails, see [Troubleshooting](docs/user-guide.md#troubleshooting).

## Documentation

| I want to | Read |
| --- | --- |
| Set paths and keys, change the load order or a mod, find the files, solve a problem | [User guide](docs/user-guide.md) |
| Make a collection from a mod list | [Build a collection](docs/build-collection.md) |
| Make voice files for the dialogue | [Voices guide](docs/voices-guide.md) |
| **Change the code** | [CONTRIBUTING.md](CONTRIBUTING.md): the development environment, the checks and the rules |
| Understand the code | [Architecture](docs/architecture.md): the modules, the data and where to start |
| Know why the project is as it is | [Decision records](docs/adr/README.md) |
| Examine the security, or report a vulnerability | [SECURITY.md](SECURITY.md) |
| Write documentation | [Writing rules](docs/writing-style.md) |

[AGENTS.md](AGENTS.md) has the instructions for AI coding agents.

## License

The source code of this project is in the public domain. You can copy, change, publish, use, sell and distribute
it for all purposes, with no conditions. For the full text, see [UNLICENSE](UNLICENSE).

The compiled program and the Docker image also contain software of other authors, for example LAME (LGPL) and
delta_plugin (GPL). Their licences have conditions. [THIRD-PARTY.md](THIRD-PARTY.md) lists the software and its
licences, and tells how to get the source code.
