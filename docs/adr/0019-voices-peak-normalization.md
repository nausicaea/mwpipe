# ADR-0019: Normalize the peak of the voice files, and encode them one time with LAME

- Status: Accepted (the open question is answered by ADR-0021)
- Date: 2026-12-19

## Context

The step keeps the MP3 file of the TTS server without a change. Thus the loudness can be different between
voices and between models. MVG sets each clip to a peak of approximately −1 dBFS, because the files of Voices of
Vvardenfell have their peaks there (see [the research note](../design/morrowind-voice-generator.md)). MVG uses
one gain for each clip, not `loudnorm`, because `loudnorm` caused artifacts in speech. ADR-0017 decides to
normalize the peak, but the image must stay small.

ADR-0011 says that the image has no ffmpeg. ffmpeg and its libraries were approximately 111 MiB unpacked and
48 MiB compressed (see [the research note on tes3cmd](../design/tes3cmd-in-rust.md)). mwpipe decodes MP3 and WAV
with `symphonia`, but it has no MP3 encoder.

An encoding of an MP3 file loses some quality. The server encodes its MP3 one time now. If mwpipe asks the
server for WAV (`response_format: "wav"`) and encodes the MP3 itself, there is still only one encoding.

## Options

1. **Change the `global_gain` fields in the MP3 frames**, as mp3gain does. A change of 1 changes the level by
   1.5 dB. No new crate and no new encoding, but new code to read and write the side information of the frames
   (an estimate: 200 lines and 150 lines of tests), and steps of 1.5 dB.
2. **Ask for WAV, apply the gain, and encode with `rusty_mp3`** (pure Rust, Apache-2.0, ≈ 375 KiB). It can also
   replace `symphonia`. The [audit](../design/rusty-mp3-audit.md) found a good decoder, but an encoder of
   unknown quality, one owner with 255 young crates, and environment variables that change the output.
3. **Ask for WAV, apply the gain, and encode with LAME** (`mp3lame-encoder`, ≈ 210 KiB, LGPL, built from C
   source). `symphonia` stays for the decoding.
4. **ffmpeg in the image**, as a subprocess.

## Decision

We use option 3, because LAME is the mature reference encoder and the binary becomes only ≈ 210 KiB larger.
Option 2 is the fallback if the LGPL of LAME is a problem.

- The step asks the server for WAV. It decodes the WAV file, applies one gain so that the peak is −1 dBFS, and
  encodes one MP3 file: mono, the sample rate of the server, 64 kbps CBR (the bit rate of the files of VoV).
  The cache keeps this MP3 file. The cache key does not change.
- If a server cannot send WAV, the step asks for MP3, as now, and decodes it before the gain. This file has two
  encodings.
- The files that are in the cache already stay as they are. A new file of the same voice replaces an old file
  only when its cache key changes.
- A listening test on the spike branch of ADR-0017 compares the files of LAME with the files of the server
  before the change goes to `main`.

## Consequences

- Good: All new files have one level and one format, set by mwpipe.
- Good: There is one encoding, as now, thus the quality stays the same.
- Good: The image stays small (≈ 210 KiB more), with no ffmpeg.
- Bad: The build needs a C compiler for LAME (the `rust-tools` stage has `g++`).
- Bad: LAME is under the LGPL, and the binary contains it statically. See "Open question".
- Bad: The files in the cache before the update keep their old level, until their cache key changes.
- Bad: A new crate: `mp3lame-encoder` (and `mp3lame-sys`). Renovate must pin and update it.

## Open question

The obligations of the LGPL for a binary that contains LAME statically need a discussion. For example: must the
image or the repository contain the licence text of LAME, and must a user be able to link the binary with a
different LAME? The maintainer decides this later, before the first release with LAME.
