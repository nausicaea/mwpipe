# Build a collection from a mod list

The `build-collection` command changes a list of mod URLs into a draft collection on your Nexus account. The mod lists
of the maintainer in [`modlists/`](../modlists) are examples. Nexus Premium is necessary.

The command does these steps:

1. It downloads every archive.
2. It installs the archives into a scratch setup. It does not change your `openmw.cfg`.
3. It sorts the plugins with plox.
4. It uploads the bundle (`collection.json` and `loadOrder` in a `.7z` file) as a **draft** revision. Publish the draft
   revision on the website.

```sh
./mwpipe.sh build-collection - --name "My Morrowind list" < modlist.txt
./mwpipe.sh build-collection - --collection qheyjt < modlist.txt    # add a revision to your collection
./mwpipe.sh build-collection - --name "My Morrowind list" --no-upload \
    --output-dir "/path/to/openmw/collection-out" < modlist.txt     # build and examine only
```

`-` reads the list from stdin. You can also give the path of a file below `$OPENMW_DATA_DIR`: the container cannot see
other folders.

## The mod list

The file has one URL on each line. A `#` starts a comment.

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

The collection keeps the order of your list for the data directories. The load order of the
collection is the plox result. The `plox_rules` of `config/overrides.json` also apply (see
[Load order](user-guide.md#load-order)).

## Test a mod list without Nexus Collections

With `--install`, mwpipe does not upload. It installs the built `collection.json` into your setup
with the steps of `run`: download, install, configure, sort, delta, groundcover and lightfix.

```sh
./mwpipe.sh build-collection - --name "My Morrowind list" --install < modlist.txt
./mwpipe.sh build-collection - --name "My Morrowind list" --install --clean --check-textures < modlist.txt
```

- The mods go into `ModData/<name-slug>/`. mwpipe writes `openmw.cfg` (with a backup).
- The load order is the plox result of the build. `--sort` and the other `run` options apply.
- `config/overrides.json` applies, as with `run`.
- The built collection becomes the current collection. Thus `./mwpipe.sh run` without a collection
  installs it again. To go back to a Nexus collection, give its URL to `run`.

## Output files

mwpipe writes `collection.json`, `collection-data.json`, the bundle and `load-order.txt` to `--output-dir`. The default
directory is in the state volume, and the host cannot browse this volume. Use a directory below `$OPENMW_DATA_DIR`
instead.

## Limits and details

- The bundle must be smaller than 100 MiB.
- FOMOD installers use their defaults, unless you select options with `+` lines.
- mwpipe stores the folder selections as an `mwpipe` key in `collection.json`. `mwpipe run` uses these selections
  again. `mods.<key>.data` in `overrides.json` has priority. Vortex ignores the selections.
- `--collection` takes the numeric ID, the slug (`qheyjt`), the slug and a revision (`qheyjt@1`) or the collection URL.
  You must own the collection. The upload always adds a new revision. A revision that you give only selects the
  revision that mwpipe looks up.
- With `--collection`, mwpipe uses the name of the collection again. If the API does not report the name for a numeric
  ID, use `--name` one time. mwpipe then remembers the name.
