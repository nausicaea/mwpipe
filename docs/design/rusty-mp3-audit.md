# Research note: audit of the crate rusty_mp3 1.4.0

Status: research only. Date: 2026-12-19. This note records an audit of `rusty_mp3` for the peak normalization
of ADR-0019. It makes no decision.

## Question

`rusty_mp3` is a pure-Rust MP3 decoder and encoder. It could replace `symphonia` and give the encoder that the
peak normalization needs. Is the crate safe and reliable enough for mwpipe? The crate has more than one million
downloads, but it is only some months old. Why?

## The project

| Item | Value |
| --- | --- |
| Licence | Apache-2.0 |
| Dependencies | none at run time (one dev-dependency) |
| Build script | none (`build = false`) |
| Source | ≈ 20,000 lines in `src/` |
| First version | 0.7.0, 2026-08-12. Approximately 20 versions since then; 1.4.0 is from 2026-12-18. |
| Owner on crates.io | one user (`Ttimmahlax`). The authors field gives "Mata Network". |
| Other crates of the owner | 255, all made from 2026-06 on: rewrites of FFmpeg, H.264, H.265, AV1, Opus, AAC, mimalloc, libxml2, Intel ISA-L, FreeRTOS and more |
| Crates that depend on it | 10, with 1 to 196 downloads each |

### The downloads

Of 1,063,742 downloads, 954,843 are for the version 1.0.5 (2026-10-24). In December 2026, the old versions get
approximately 50,000 downloads each day, and the current versions get fewer than 1,100 each day. The 10 crates
that depend on `rusty_mp3` cannot cause this. The most probable cause is an automated job (for example a CI job
or a mirror) that downloads one pinned version again and again. Thus the number of downloads gives no
information about the use or the quality of the crate.

## The code

- **No network, no processes, no file access** in the library code. The file access in `lib.rs` is in the
  tests.
- **`unsafe`:** 114 times, in 8 files: the SIMD kernels of the decoder and the encoder, and `Vec::set_len`
  after a kernel writes the output. The code has a `SAFETY` comment at each `set_len` that I examined. I did not
  examine each SIMD kernel.
- **Environment variables change the encoder.** The default build reads `MP3_RESERVOIR`, `MP3_RESV_GAIN`,
  `MP3_RESV_LOOKAHEAD`, `MP3_THR_CAP`, `MP3_SMR_DB`, `MP3_SHORT_SHAPE` and `MP3_STEREO`. They change the output
  of the encoder with no warning. The documentation of the crate says that the default build never reads the
  environment; this is true only for the decoder (`MP3_ISA`, `MP3_CENSUS` need the feature `env-tuning`).
  mwpipe sets none of these variables, but a user or an image could.
- **Comments name a known bug** of the bit reservoir (MPEG-1 only, "Known follow-up bug"), and the code uses
  `unwrap()` in the library where a comment says that it cannot fail.
- **The conformance claims cannot be checked with the package.** The test of the ISO vectors needs the
  variable `MP3_ISO_VECTORS` and files that are not in the package. Without them, the test prints "SKIPPED" and
  passes. The package has no copy of the corpus of 678 files that the README names. I did not compare the
  package with the repository on GitHub.

## Tests that I did

All tests used the release profile of mwpipe or debug assertions, on Linux x86-64.

| Test | Result |
| --- | --- |
| The test suite of the package (`cargo test --release`) | 186 tests pass, 3 ignored (the ISO test skips, see above) |
| Decode 9 MP3 files from ffmpeg with LAME (8–48 kHz, mono and stereo, CBR and VBR, MPEG-1, MPEG-2 and MPEG-2.5, with an ID3 tag), and compare with the ffmpeg decoder | Equal to the ffmpeg output to approximately 1e-6 (113–122 dB). The decoder keeps the encoder delay and the padding at the start and the end; ffmpeg removes them with the gapless data. |
| Decode 20,000 damaged inputs (truncated files, changed bits, random bytes, random data with frame syncs), with debug assertions and overflow checks | No panic, no error, no case slower than 7 ms |
| Encode speech (flite, 24 kHz and 44.1 kHz, mono, 32 to 128 kbps) and decode with ffmpeg | Valid files, no ffmpeg error, correct gapless data, the size of the LAME files |
| Normalize a test tone from −32.5 dBFS | Peak −1.0 dBFS after the encoding |
| Size of a release binary (strip, LTO) | `rusty_mp3` ≈ 375 KiB; `symphonia` (MP3, PCM, WAV) ≈ 290 KiB; LAME (`mp3lame-encoder`) ≈ 210 KiB more |

The SNR of the encoded speech is higher with `rusty_mp3` than with LAME. This does not show that it sounds
better: SNR is not a perceptual measure, and LAME removes high frequencies on purpose. Only a listening test can
compare the two encoders.

## Results

- Good: The decoder agrees with ffmpeg and is robust against damaged files. This is important, because mwpipe
  decodes the voice files of mods.
- Good: The licence, the size and the absence of dependencies and of a build script fit mwpipe.
- Risk: One owner made 255 crates of large codecs in approximately 6 months. The crate is young and changes
  frequently. There is no sign of use by other projects. If the owner stops, mwpipe must keep a fork or change
  the encoder.
- Risk: Environment variables can change the output of the encoder.
- Risk: The quality of the encoder is not known. It is the newest part of the crate ("the first pure-Rust MP3
  encoder").

## Alternative: LAME

`mp3lame-encoder` 0.3.0 binds LAME (`mp3lame-sys` builds LAME from its C source). LAME is approximately 25 years
old and is the reference MP3 encoder. The binary becomes ≈ 210 KiB larger, and `symphonia` stays for the
decoding. The build needs a C compiler (the `rust-tools` stage of the `Dockerfile` has `g++`). LAME is under the
LGPL: a binary that contains LAME statically must let the user link it again with another version of LAME. The
source of mwpipe is public, thus a user can build it again; examine this before a release.

## Recommendation

Use the decoder of `rusty_mp3` only if mwpipe also uses its encoder; `symphonia` is sufficient for the decoding.
For the encoder, LAME has less risk. `rusty_mp3` is acceptable if the LGPL is a problem, with these conditions:
pin the exact version, examine each update, and remove the encoder variables from the environment of mwpipe.
In both cases, do the listening test of ADR-0017 first.
