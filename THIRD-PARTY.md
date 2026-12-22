# Third-party software in the mwpipe images

The source code of mwpipe is in the public domain ([UNLICENSE](https://github.com/nausicaea/mwpipe/blob/main/UNLICENSE)).
The compiled program and the Docker image also contain software of other authors, with other licences. If you give the
program or the image to other persons, obey these licences too.
[ADR-0021](https://github.com/nausicaea/mwpipe/blob/main/docs/adr/0021-third-party-licences.md) has the reasons.

## Contents

| Software | Licence | How the image uses it |
| --- | --- | --- |
| [LAME](https://lame.sourceforge.io/), through `mp3lame-encoder` and `mp3lame-sys` | LGPL-3.0 (the files of LAME: LGPL-2.0 or later) | A static library in `mwpipe` |
| [Symphonia](https://github.com/pdeljanov/Symphonia) | MPL-2.0 | Crates in `mwpipe` |
| Other crates and the Rust standard library | MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0 and others | In `mwpipe`, `delta_plugin` and `plox` |
| [delta_plugin](https://gitlab.com/portmod/delta-plugin) | GPL-3.0-or-later | A separate program |
| [plox](https://github.com/rfuzzo/plox) | MIT. It contains `bsatoollib` (GPL-3.0), thus the GPL-3.0 applies to the compiled program. | A separate program |
| [GOCoverify](https://gitlab.com/modding-openmw/gocoverify), [Lumenaire](https://gitlab.com/modding-openmw/lumenaire) | GPL-3.0-or-later | Separate programs |
| [tes3cmd](https://github.com/john-moonsugar/tes3cmd) | MIT | A separate program |
| [7-Zip](https://github.com/ip7z/7zip) | LGPL-2.1-or-later, a part with the unRAR restriction, and BSD | A separate program |
| Alpine Linux packages (BusyBox, apk-tools, Perl, libarchive and others) | GPL-2.0, MIT, BSD and others | The base system |

**mwpipe uses LAME. The LGPL-3.0 applies to LAME and to its use in mwpipe.**

## Licence texts

The image has all licence texts in `/usr/share/licenses/`. To copy them to your computer:

```sh
docker create --name mwpipe-licences ghcr.io/nausicaea/mwpipe:<tag>
docker cp mwpipe-licences:/usr/share/licenses ./mwpipe-licences
docker rm mwpipe-licences
```

| Path | Contents |
| --- | --- |
| `mwpipe/`, `delta_plugin/`, `plox/` | The licence of the program, and `THIRD-PARTY.txt`: the crates in it, with their licences |
| `gocoverify/`, `lumenaire/`, `tes3cmd/`, `7zip/` | The licence files of the tool |
| `rust/`, `go/` | The licences of the standard libraries |
| `alpine/` | `PACKAGES.txt`: the packages with their licences, and the licence files of the packages |
| `common/` | Standard texts, for example `GPL-3.0-or-later.txt` |

## Source code

Each image `ghcr.io/nausicaea/mwpipe:<tag>` has a source image `ghcr.io/nausicaea/mwpipe:<tag>-source`. It has the
source code of all programs in the image, with all crates and Go modules, the scripts that build them, and the source
archives of the Alpine packages. You cannot start it. To copy its files to your computer:

```sh
docker create --name mwpipe-sources ghcr.io/nausicaea/mwpipe:<tag>-source none
docker cp mwpipe-sources:/ ./mwpipe-sources
docker rm mwpipe-sources
```

If you give the program image to other persons, also give them the source image.

## Procedure: build mwpipe with a different LAME

You can change LAME and use it in mwpipe. You need Rust and a C compiler.

1. Copy the source image to your computer (see [Source code](#source-code)), and go to the folder `mwpipe`.
2. Copy the crate with LAME out of the folder `vendor`:

   ```sh
   cp -R vendor/mp3lame-sys ../mp3lame-sys
   ```

3. Change the C files in `../mp3lame-sys/lame`, or replace them with a different version of LAME.
4. Tell cargo to use your copy:

   ```sh
   printf '\n[patch.crates-io]\nmp3lame-sys = { path = "../mp3lame-sys" }\n' >> Cargo.toml
   ```

5. Build the program. The result is `target/release/mwpipe`:

   ```sh
   cargo build --release --offline
   ```

To use this program in a container, mount it on `/usr/local/bin/mwpipe`. Build it for the target
`x86_64-unknown-linux-musl` or `aarch64-unknown-linux-musl` for this.
