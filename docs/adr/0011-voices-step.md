# ADR 0011: Make voice files for Voices of Vvardenfell in an optional step, with a TTS service of the user

## Status

Accepted. Date: 2026-12-08.

## Context

Kezyma's Voices of Vvardenfell (VoV) plays an MP3 file for each dialogue line. In OpenMW 0.51 and later, its
Lua script works with no patch. VoV supplies files for the lines of the base game. The lines of mods and the
lines that a mod changed have no file, or a file with the old text.

Local TTS models (open weights) can make these files. The files are large, and a voice can be a copy of a real
voice. Thus mwpipe must not distribute audio. Many TTS servers (LocalAI, Kokoro-FastAPI, TTS-WebUI, OpenVINO
Model Server) have the OpenAI-compatible endpoint `POST /v1/audio/speech`. Docker Model Runner has no TTS
backend.

The design is in [docs/design/voices.md](../design/voices.md).

## Decision

- mwpipe has an optional `voices` step (`--voices`, or `--steps voices`). The default steps do not include it.
  It runs after `lightfix`. It stops if no `data=` directory has VoV.
- mwpipe is only the harness. The user supplies the TTS service and the voices. mwpipe distributes no audio.
- The interface to the service is the OpenAI-compatible speech endpoint. mwpipe sends a voice and the
  text, and requests MP3. mwpipe does not encode audio: the image has no ffmpeg (approximately 110 MiB).
  OpenMW plays MP3 files with all sample rates and bit rates. mwpipe makes sure that the answer is MP3.
- mwpipe reads the dialogue, NPC and creature records itself (`src/tes3.rs`, `src/voices/records.rs`). It does
  not use `tes3conv`.
- The step follows the lookup order of the VoV script. It makes one file for each race and sex that has no file,
  and an actor file for an NPC that has its own voice. It makes again the lines whose text is different from the
  base game (and from Patch for Purists, if the load order has it). It uses the 80/20 rule: it ignores the cell
  condition and the conditions that only remove speakers.
- All voice settings are in `config/voices.toml`. The mod-list syntax has no voice settings.
- The output is `GeneratedVoices/`, the last `data=` entry. A manifest (`<state>/voices.json`) and a cache
  (`<cache>/voices/`) make the step idempotent: a run removes the files that a voice pack now supplies.
- The voice `original` clones the voices of the game. mwpipe makes a reference clip for each race and sex, and
  for each character with voice files of its own, from the voiced lines of the game (sound files and words).
  The method of giving the clip to the service is a setting: a LocalAI voice profile, a folder that the
  service reads, or JSON fields in each request. Thus no one TTS server is required. mwpipe sends clips only
  with `VOICE_CLONING_CONSENT=yes`.
- The new crate `toml` reads `voices.toml`. The new crate `symphonia` (MP3 feature only, pure Rust) decodes the
  clips of the game, because the image has no ffmpeg.

## Consequences

- A user can voice the lines of a collection with no change to mwpipe for each TTS server.
- The generation is slow on a CPU (hours for a large collection). `--dry-run` shows the number of lines and
  characters first, and the cache keeps the work of an interrupted run.
- Lines with the player name lose the name, because one file serves all players.
- The TTS server must support `response_format: "mp3"`. The server selects the sample rate and the bit rate,
  thus the files of different servers can have different formats.
- A change in the lookup order of VoV needs a change in `src/voices/mod.rs`.
- A clone of a voice is only as good as the model and the clip. The default of 10 s is a compromise; the user
  can change it. A character whose lines are only in scripts with more than one owner gets no reference.
- The collection author decides if the collection has the VoV module for Patch for Purists. mwpipe does not
  check it.
