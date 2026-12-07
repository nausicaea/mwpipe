# Design decisions

This file records the design decisions of mwpipe and the reasons for them. Read it before you propose a large
change. If a decision changes, update this file in the same pull request.

Each decision has a status: **accepted** (the code follows it) or **rejected** (mwpipe does not do this).

## D1: Run the post-processing tools as subprocesses

**Status:** accepted (2026-12)

mwpipe starts plox, delta_plugin, GOCoverify, Lumenaire and tes3cmd as subprocesses (`src/tools.rs`). It does
not link to them as libraries.

**Reasons:**

- delta_plugin has no library. Its `[lib]` target is only a proc-macro. All of its logic is in private modules
  of `main.rs`.
- GOCoverify and Lumenaire are Go programs. Their logic is in `internal/` packages, and other Go modules cannot
  import them. To link them, we would have to fork each tool, build it with cgo as a C archive and write FFI
  bindings.
- plox has a library, but its entry point `commands::sort` is the command line in a function. It reads its
  rules from the current directory and downloads them with its own HTTP client (reqwest). Linking it adds
  many dependencies and a second network path that the tests cannot replace.
- delta_plugin, GOCoverify and Lumenaire use the GPL-3.0. If we link them statically, the mwpipe binary must
  also use the GPL. mwpipe uses the Unlicense.
- The current design already gives the benefits of linking: the `Runner` trait lets the tests replace the
  tools, and the `Dockerfile` pins each tool by commit or by SHA-256. Renovate keeps the versions current.

**Do this, if you want closer integration:** read the output files of the tools, or ask the upstream authors
for a library API.

## D2: Keep mwpipe, and do not replace it with an existing mod manager

**Status:** accepted (2026-12)

No other tool does all of these:

- install a Nexus collection for OpenMW on Linux, without a GUI, from a URL;
- run the full post-processing chain after the install;
- make a Nexus collection from a mod list in a text file (`build-collection`);
- run in a pinned Docker image, and run again safely.

The alternatives that we examined:

| Tool | Why it does not replace mwpipe |
| --- | --- |
| umo and momw-configurator (Modding-OpenMW.com) | See D3. |
| portmod | It uses its own package repository, not Nexus collections. |
| Mod Organizer 2 | It runs on Windows (or with Wine) and does not fully support OpenMW. |
| Limo, LAME, Nerevarine Organizer | GUI managers. They do not install Nexus collections and do not run the post-processing tools. |
| Nexus Mods App | It does not support Morrowind (as of 2025). |

## D3: Do not use umo

**Status:** rejected (2026-12)

The maintainer used umo before mwpipe. These are the reasons for a different tool:

1. **The `nxm://` handler.** `umo setup` registers umo as the handler for `nxm://` and `momw://` links. On
   macOS, terminal programs cannot handle a protocol, so umo needs a separate `umo.app`. This gives a bad user
   experience. (With Nexus Premium, umo does not use the handler for downloads. But the setup still installs
   it.) mwpipe registers no handler. It takes a URL or an `nxm://` link as an argument.
2. **A fragile installation.** The installation of umo and its tools pack broke easily on the maintainer's
   computers. mwpipe needs only Docker on the host.
3. **A format that only Modding-OpenMW.com uses.** umo moves the mod lists away from Nexus Mods into a format
   of the Modding-OpenMW.com website. It is hard to extend and change these lists, and you cannot share the
   result as a Nexus collection. mwpipe uses Nexus collections and plain-text mod lists (`modlists/`), which
   git can compare.
4. **Customisation.** The customisation options of umo were difficult to use. mwpipe uses
   `config/overrides.json` and the `+`, `-` and `!` lines of a mod list.

The benefit of umo that mwpipe does not have: a community maintains the Modding-OpenMW.com lists and tools,
not one person.

## D4: Do not generate navigation meshes

**Status:** rejected (2026-12)

mwpipe does not run `openmw-navmeshtool`.

**Reasons:**

- The generation can take a very long time. mwpipe must not force this on all users.
- OpenMW already generates the navigation meshes while the game runs, and the user can control this in the
  OpenMW settings and launcher. The user can also run `openmw-navmeshtool` manually.

## D5: Do not resolve dependencies between mods

**Status:** rejected (2026-12)

mwpipe does not find or install the dependencies of a mod.

**Reason:** the author of the collection or of the mod list selects the mods. Thus the author is responsible
for the dependencies.

## D6: Use pinned mod versions, and do not check for updates

**Status:** accepted (2026-12)

mwpipe installs the files that the collection or the mod list names. It does not look for newer versions of a
mod.

**Reasons:**

- A pinned list gives the same result each time. mwpipe verifies each archive by its MD5.
- An update must be a decision of the author of the list. To update a mod, change the file ID in the mod list
  and make a new revision of the collection.
