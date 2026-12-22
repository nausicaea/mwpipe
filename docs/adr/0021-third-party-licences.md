# ADR-0021: Obey the licences of the software in the images, and publish its source code

- Status: Proposed
- Date: 2026-12-22

## Context

The source code of mwpipe is in the public domain (Unlicense), and it must stay there. But the compiled program and
the images contain software of other authors ([#112](https://github.com/nausicaea/mwpipe/issues/112)):

- mwpipe contains LAME statically (ADR-0019). The LGPL-3.0, section 4, permits this for a program under any licence.
  The program needs a notice and the texts of the LGPL and the GPL. A user must be able to build it with a changed
  LAME.
- mwpipe contains Symphonia (MPL-2.0). The recipient must know how to get its source code.
- The image contains programs under the GPL: delta_plugin, GOCoverify, Lumenaire, BusyBox and apk-tools. plox is under
  the MIT licence, but it contains the crate `bsatoollib` (GPL-3.0). Thus the GPL-3.0 applies to its binary. These
  licences need their text and the complete source code of the exact version.
- The MIT, BSD, ISC and Apache licences need their copyright notices.

Before this decision, the image had only the licence of 7-Zip, and its label told that all contents use the
Unlicense.

Two other parts of the repository had a related problem:

- `data/fallback_keys.txt` had the same 573 keys in the same order as `importer.cpp` of OpenMW (GPL-3.0).
- `mwpipe-localai` was a public image. It is LocalAI with its CUDA backend. Nobody examined whether we can distribute
  all of its contents.

This record is a technical reading of the licences. It is not legal advice.

## Options

1. **Keep the contents. Add all licence texts to the image, and publish an image with the source code.**
2. **Remove LAME**: encode with `rusty_mp3` (Apache-2.0), or load LAME as a shared library of Alpine. The GPL programs
   stay in the image, thus the work of option 1 is still necessary.
3. **Only link to the source code** of the other projects. The GPL-3.0 permits this, but we must make sure that each
   link continues to work. For a GPL-2.0 program, a link to a server of a different project is possibly not
   sufficient. GitLab deletes old CI artifacts, and Alpine deletes old packages.
4. **Change the licence of mwpipe to the GPL.** This is not necessary, because mwpipe starts the GPL programs as
   subprocesses (ADR-0001).

## Decision

We use option 1.

- The licence of the source code stays the Unlicense, also in `Cargo.toml`. LAME stays in the binary. This answers the
  open question of ADR-0019.
- `/usr/share/licenses/` in the image has the licence texts and the notices. The build makes the lists of the crates
  and of the Alpine packages, and it stops if a crate gives no licence.
- `THIRD-PARTY.md` has the notice for LAME, an overview, and the procedure to build mwpipe with a changed LAME.
- `docker build --target sources` makes the source image. `docker.yml` publishes it with each program image, for
  releases and for `main`, as `<tag>-source`. It gets its tag before the program image. The source code comes from
  the same commits and from the same package versions as the programs.
- The label `org.opencontainers.image.licenses` has the main licences of the contents.
- `deny.toml` lists the permitted licences for the crates of mwpipe, and CI checks them. A new licence needs a decision
  of the maintainer. GPL and AGPL crates are not permitted.
- mwpipe has no key list for `Morrowind.ini`. It reads the applicable sections of the file of the user. OpenMW ignores a
  key that it does not know.
- `mwpipe-localai` is private. Only its `Dockerfile` is public, and users build the image. The workflow stops if the
  package is public. This supersedes the publication in ADR-0015.

## Consequences

- Good: mwpipe stays in the public domain, and the images have the texts and the source code that the licences need.
- Good: A user can build all programs again if an upstream project or an archive disappears.
- Good: The import of `Morrowind.ini` has no data from OpenMW, and it also reads keys that a new OpenMW version adds.
- Bad: The build takes longer, and it needs the archives of Alpine. The registry keeps some hundreds of MiB more for
  each version of the contents.
- Bad: Users of a rented GPU must build the LocalAI image and push it to a private registry.
- Bad: `openmw.cfg` can get some `fallback=` lines that OpenMW does not use. OpenMW then writes a line to its log.
- Bad: The images from before this decision do not have these files. The maintainer decides if they stay in the registry.
