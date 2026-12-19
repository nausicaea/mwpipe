# ADR-0017: Improve the voices step with the results of the comparison with MVG

- Status: Accepted
- Date: 2026-12-19

## Context

The research note [Compare the voices step with Morrowind Voice Generator](../design/morrowind-voice-generator.md)
and the research note [An index for the scan of the voices step](../design/voices-scan-index.md) give a list of
possible changes. The maintainer makes the voice files only for their own installation. This ADR records which
changes mwpipe makes, which it does not make, and which need more discussion. ADR-0018 gives the details of the
text rules, and ADR-0019 the details of the peak normalization.

## Options

For each possible change of the research notes:

1. Implement it.
2. Do not implement it, and record the reason.
3. Discuss it again before a decision.

## Decision

### Measure first, on a spike branch

These checks are done one time on a real load order, on a spike branch. The spike branch is not merged.
Its results go into the research notes.

1. **The time of each phase of the scan** (`read_load_order`, `base_texts`, `voice_index`, `references`,
   `apply`). The results decide which phases need an index or a cache (see the research note on the index).
2. **The transcripts of the reference clips.** Transcribe the clips with `POST /v1/audio/transcriptions` of
   LocalAI and compare the words with the records. The result decides if a transcription is necessary.
3. **The effect of the text rules of ADR-0018.** Count the lines that each rule changes: the stage directions
   (for each type of bracket), `%Global`, `%PCName` as a form of address and in a sentence, and the correction of
   "a" and "an". The counts show the value of each rule and the number of lines that the first run after the
   update makes again.
4. **The MP3 encoder of ADR-0019.** A listening test of files that the encoder made, against the files of the
   server now.

### Implement

1. **`reference_seconds = 6` is the default.** The maintainer makes the voices with 6 s now, and the analysis
   of MVG agrees. The change is in the default of the code and in the example `voices.toml`. A user who sets
   `reference_seconds = 12` in `voices.toml` keeps the old files.
2. **Send the language to the TTS server**, if LocalAI gives the value to omnivoice-cpp. First, examine the
   LocalAI code. If LocalAI does not give the value to the backend, do not add the setting.
3. **The text rules of ADR-0018:** the pronunciation dictionary, the rules of the dictionary for each voice,
   the removal of stage directions, the replacement of `%Global`, the two settings for `%PCName` with the
   correction of "a" and "an", and the text overrides. All rules are in `voices.toml`.
4. **A report of the changed lines in the log.** The step logs the number of lines whose text a mod changed
   (`regenerate_changed`) at the `info` level. With `-v`, it logs each line: the info ID, the source, the old
   text and the new text.
5. **`voices preview`.** A command that makes the files of one line (`--line <info ID>`) or of one character
   (`--actor <actor ID>`). It uses the same plan, text rules and cache as the step. It does not write to
   `GeneratedVoices/` and does not change the manifest. The files stay in the cache, thus the next run does not
   send them to the server again. `--dry-run` shows the texts and makes no file.
   - The command writes the files to a folder on the host: a new bind mount `VOICE_PREVIEW_DIR` (default
     `./voice-preview`), as `TTS_REFERENCE_DIR`. `mwpipe.sh` makes the folder, thus it belongs to the user.
     The user does not look in the Docker volume of the cache.
   - The folder also gets an `index.html`: for each file, the speaker, the text and an audio player. The user
     opens it in a browser (`file://`). This needs no web server, no port and no new crate.
   - Each command replaces the contents of the folder.
6. **Peak normalization** with a small image, as ADR-0019 gives.

### Do not implement

1. **Export of a pack for a mod manager.** The maintainer makes the files only for their own installation, and
   mwpipe distributes no audio (ADR-0011). `GeneratedVoices/` with its `data=` lines is sufficient.
2. **Split guidance pass, batched scores and batches in omnivoice-cpp.** These changes are in the TTS backend,
   not in mwpipe. A patched LocalAI image would change ADR-0016 and need maintenance for each update of
   LocalAI. A shorter reference clip gives a part of the gain with no change to the backend.
3. **Emotion spans.** The work is large: a file of tags, a voice for each emotion, the joined audio of the parts,
   new cache keys, and a method to make the tags. The game has clips with emotion for only some emotions. The
   value for the work is low now.

A new ADR can change these decisions.

### Discuss again

1. **`voices forget` with a filter.** The command is wanted, but the filters need a discussion first.
2. **More filters for the scope of a run** (race, sex, speaker, text length, unique lines). The same discussion,
   because the two features must use the same filters.
3. **A Cargo workspace.** The voices code (approximately 6,000 lines without blank lines and comments) shares
   `util`, `settings`, `tes3`, `bsa`, `openmw_cfg` and the HTTP client of `nexus` with `run` and
   `build-collection`. It does not use the install code. `tests/architecture.rs` already checks these
   boundaries (ADR-0009). A workspace with one crate for each part and one binary would let Cargo check the
   boundaries and keep the audio crates out of the other parts. Two binaries would change the Docker usage and
   give no advantage: `voices` needs the `openmw.cfg` that `configure` writes, and both are in one image.

## Consequences

- Good: The spike gives measurements before mwpipe gets an index, a cache of the references or a
  transcription.
- Good: The text rules change the cache key only of the lines whose spoken text changes (ADR-0018).
- Good: `voices preview` gives a fast check of a voice or of a text rule, and its work is not lost.
- Bad: The new default of `reference_seconds` makes all files of the voice `original` again for a user who does
  not set the value. The release notes must say this.
- Bad: `voices preview` is a new command and a new bind mount: the command-line interface and `compose.yaml`
  become larger.
