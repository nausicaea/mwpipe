# ADR-0011: Make voice files for Voices of Vvardenfell in an optional step, with a TTS service of the user

- Status: Accepted (the step in `run` is superseded by ADR-0013, the single output directory by ADR-0014)
- Date: 2026-12-08

## Context

Voices of Vvardenfell (VoV) plays an MP3 file for each dialogue line of the base game. The lines of mods have
no file. Local TTS models can make them, but mwpipe must not distribute audio: the files are large, and a
voice can be a copy of a real voice. Many TTS servers have the OpenAI-compatible endpoint
`POST /v1/audio/speech`. The design is in [docs/design/voices.md](../design/voices.md).

## Decision

- An optional `voices` step runs after `lightfix` (since ADR-0013, the command `voices`). It stops if no
  `data=` directory has VoV.
- The user supplies the TTS service and the voices. mwpipe sends the text to the OpenAI-compatible endpoint
  and requests MP3. The image has no ffmpeg.
- mwpipe reads the records itself (`src/tes3.rs`). It follows the lookup order of the VoV script and ignores
  the conditions that only remove speakers.
- `config/voices.toml` has all voice settings. The output is `GeneratedVoices/`. A manifest and a cache make
  the step idempotent.
- The voice `original` makes reference clips from the game voices. mwpipe sends them only with
  `VOICE_CLONING_CONSENT=yes`.
- New crates: `toml`, and `symphonia` (MP3 only) to decode the clips.

## Consequences

- Good: Each TTS server with the endpoint works without a change to mwpipe.
- Bad: The generation is slow on a CPU. `--dry-run` shows the size first, and the cache keeps the work.
- Bad: Lines with the player name lose the name.
- Bad: The server selects the MP3 format, and a change in the lookup order of VoV needs a code change.
