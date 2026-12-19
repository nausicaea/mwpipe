# ADR-0019: Normalize the peak of the voice files without a new encoder in the image

- Status: Proposed
- Date: 2026-12-19

## Context

The step keeps the MP3 file of the TTS server without a change. Thus the loudness can be different between
voices and between models. MVG sets each clip to a peak of approximately −1 dBFS, because the files of Voices of
Vvardenfell have their peaks there (see [the research note](../design/morrowind-voice-generator.md)). MVG uses
one gain for each clip, not `loudnorm`, because `loudnorm` caused artifacts in speech. ADR-0017 decides to
normalize the peak, but the image must stay small.

ADR-0011 says that the image has no ffmpeg. ffmpeg and its libraries were approximately 111 MiB unpacked and
48 MiB compressed (see [the research note on tes3cmd](../design/tes3cmd-in-rust.md)). mwpipe can decode MP3 with
`symphonia` already, but it has no MP3 encoder.

## Options

1. **Change the gain in the MP3 frames, without a new encoding.** Each granule of an MPEG Layer III frame has a
   `global_gain` field. A change of 1 in this field changes the level by 1.5 dB. mp3gain uses this method. mwpipe
   measures the peak with `symphonia`, calculates the change, and writes the new fields. No new crate, no change
   of the image, and no loss of quality.
2. **Decode, apply the gain, and encode again with a crate that contains an MP3 encoder** (for example a binding
   of LAME). The gain can be any value, and the step can also give all files one format. The encoder makes the
   binary larger, and each encoding loses some quality.
3. **ffmpeg in the image**, as a subprocess. The same result as option 2, but the image becomes much larger.

## Decision

We use option 1. The step uses the largest change that keeps the peak at −1 dBFS or below. Thus the peak of a
file is from −2.5 to −1 dBFS. A file that is not MPEG Layer III, or that the step cannot read, stays without a
change, and the log gives a warning.

- The step normalizes each new file before it goes into the cache. The cache key does not change.
- The first run after the update normalizes the files that are in the cache already, one time. A file in the
  state directory records this. The step then copies these files into `GeneratedVoices/` again.
- The format of the file stays as the server gives it. OpenMW plays MP3 files with all sample rates and bit rates.

If option 1 does not work with the files of a TTS server, a new ADR selects option 2. Option 3 only if option 2
is not possible.

## Consequences

- Good: The image and the dependencies stay the same.
- Good: There is no new encoding, thus no loss of quality, and the change is fast.
- Bad: The gain changes in steps of 1.5 dB, thus the peaks are not all at the same level.
- Bad: The files do not get one common format (sample rate, bit rate, channels).
- Bad: mwpipe must read and write the side information of MPEG Layer III frames. This is new code with tests.
