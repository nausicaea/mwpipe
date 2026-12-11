# Research note: replace tes3cmd with a cleaner in Rust

Status: not planned. Date: 2026-12-08. This note records the research. The maintainer decided to keep
tes3cmd for now. If this changes, write an ADR (ADR-0001 says that mwpipe runs the tools as subprocesses).

## Question

The `clean` step runs `tes3cmd clean`. tes3cmd is a Perl script, thus the image contains Perl. How much
smaller is the image if mwpipe cleans the plugins itself, in Rust? What does that cost?

## Image size

Measurements from the image of PR #36 before ffmpeg was removed (linux/arm64, `docker save`). "Unpacked" is the
size on disk after the pull. "Compressed" is the size of the gzip layers, approximately the download.

| Part | Unpacked | Compressed | Used by |
| --- | --- | --- | --- |
| ffmpeg and its libraries | ≈ 111 MiB | ≈ 48 MiB | the voices step (removed in PR #36) |
| perl | 40.4 MiB | 9.7 MiB | tes3cmd only |
| tes3cmd | 0.3 MiB | < 0.1 MiB | the `clean` step (optional) |
| plox, delta_plugin | 20.2 MiB | | `sort`, `delta` (PR #36 strips them: ≈ 5 MiB less) |
| Alpine base, GOCoverify, Lumenaire, 7zz, mwpipe, libarchive | ≈ 25 MiB | | all other steps |
| **Total** | **≈ 198 MiB** | **80.4 MiB** | |

| Image | Unpacked | Compressed (estimate) |
| --- | --- | --- |
| PR #36 before the change | ≈ 198 MiB | ≈ 80 MiB |
| PR #36 now (no ffmpeg, stripped tools) | ≈ 82 MiB | ≈ 31 MiB |
| without perl and tes3cmd | ≈ 42 MiB | ≈ 21 MiB |

Thus a cleaner in Rust makes the image approximately 50 % smaller on disk, and approximately 30 % smaller to
download. Perl compresses well, thus the download gain is smaller.

Docker Desktop showed approximately 300 MB for the same image. With the containerd image store, Docker Desktop
probably counts the compressed layers and the unpacked files together: 80 MiB + 198 MiB = 278 MiB (292 MB).
Thus use one measure for each comparison.

## What `tes3cmd clean` does

mwpipe runs `tes3cmd clean --overwrite <plugin>` (`tools::tes3cmd_clean`). This runs all types of cleaning.
`cmd_clean` is approximately 250 lines of Perl. It uses the generic record reader and writer of tes3cmd
(tes3cmd has approximately 9,500 lines in total, version 0.40-PRE-RELEASE-2, MIT licence).

| Cleaning | Rule |
| --- | --- |
| Evil GMSTs | Remove the GMST records that the Tribunal and Bloodmoon editors added to plugins by mistake, if the value is the same as the known default. Two fixed tables (`%EVIL_TB`, `%EVIL_BM`). Also remove a GMST that has an empty value. |
| Duplicate records | Remove a record that is byte-for-byte the same as the record in a master, with the same header flags. 40 record types (`@CLEAN_DUP_TYPES`: ACTI ... WEAP, also CELL, INFO, LAND, PGRD). |
| Duplicate object references | In a CELL, remove a reference (FRMR group) that is the same as the reference with the same index in a master. Do not touch moved references (MVRF). |
| Cell parameters | Remove AMBI and WHGT if they are the same as in the master (Morrowind.esm can use INTV for the water height). |
| Junk cells | Remove a CELL record that has no new data (fewer than 4 sub-records, the same as in the master). |

tes3cmd also skips some plugins (save games, backups, a list of known plugins).

## What mwpipe needs for a cleaner

mwpipe has a reader for records and sub-records (`src/tes3.rs`). A cleaner also needs:

1. A writer: write the records again, with the changed sub-records, and the correct record count in the
   TES3 header (HEDR).
2. The masters: load the records of all masters of the plugin, in load order, by type and ID, and the cell
   references by cell and object index.
3. The five rules above, with the GMST tables.
4. Tests with plugins that the tests make (no game files can go into the repository).

Estimate: 600–900 lines of Rust with the tests. No new crate is necessary.

## Gains

- The image is approximately 40 MiB smaller (unpacked), as above.
- `tools::tes3cmd_clean` becomes simpler. tes3cmd finds the masters only in a "Data Files" folder next to a
  Morrowind.ini, thus mwpipe makes a work folder with symlinks now. A cleaner in mwpipe gets the paths directly.
- tes3cmd rejects plugins with OpenMW LUAL records, thus mwpipe skips them (`needs_lua_records`). A cleaner in
  mwpipe can keep the records that it does not know.
- No Perl at run time, and one tool less to pin and to update.

## Costs and risks

- **The same behaviour is not certain.** The cleaner changes the plugins of the user in place. tes3cmd has
  approximately 15 years of use in the community. A new cleaner has none. A small difference (for example, in
  the comparison of a CELL reference or in the junk-cell rule) can remove a change that a mod needs. Some
  errors are visible only in the game.
- **The tests cannot use real plugins.** CI has no game files. The tests can check the rules with small
  plugins, but not the full variety of real mods.
- **The `clean` step is optional and off by default.** Thus the gain in behaviour is for few users, but all
  users get the smaller image.
- **ADR-0001** says that mwpipe runs the tools as subprocesses. A cleaner in Rust needs a new ADR.

## Alternatives

| Option | Image | Risk | Work |
| --- | --- | --- | --- |
| Keep tes3cmd (current) | ≈ 82 MiB | none | none |
| Cleaner in Rust | ≈ 42 MiB | the behaviour can be different | 600–900 lines, a new ADR |
| Two images: default without perl, a `-clean` variant with perl and tes3cmd | ≈ 42 MiB (default) | none for the plugins | two image builds, a new ADR, `mwpipe.sh` selects the image for `--clean` |
| Copy only the Perl modules that tes3cmd uses | approximately 10–20 MiB less (not measured) | a Perl update can break it | fragile, not recommended |

## Procedure if the decision changes

1. Write an ADR that changes ADR-0001 for tes3cmd.
2. Write the cleaner as a separate mode first (for example `--clean-with mwpipe`). Keep tes3cmd as the default.
3. Compare the output of both cleaners on a real installation: the same records removed, and byte-for-byte the
   same plugins. Record each difference and its reason.
4. Make the Rust cleaner the default only when there is no difference that is not explained. Then remove Perl
   and tes3cmd from the image.
