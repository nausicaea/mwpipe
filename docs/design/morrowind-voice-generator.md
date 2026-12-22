# Research note: compare the voices step with Morrowind Voice Generator

Status: research only. Date: 2026-12-19. This note records a comparison with a similar project. It makes no
decision.

## Question

[Morrowind Voice Generator](https://www.nexusmods.com/morrowind/mods/59283) (MVG,
[source](https://gitgud.io/loregamer/morrowind-voice-generator)) also makes voice files for Voices of
Vvardenfell. What does MVG do better or do more than the voices step of mwpipe? Which ideas can mwpipe use?

## The two projects

| Item | mwpipe | MVG |
| --- | --- | --- |
| Type | A command-line program in Docker | A desktop application (Tauri v2, SvelteKit, Rust, SQLite) |
| Platform | Linux containers, also on a rented GPU | Windows first. Linux only from the source code. |
| Scope | Installs the collection, runs the tools, then the voices step | Starts from a load order that the user installed |
| Input of the load order | Its own `openmw.cfg` | MO2, `Morrowind.ini` or `openmw.cfg` |
| TTS | Each server with `POST /v1/audio/speech`. The voice `original` with `method = "localai"` (the default) also needs the LocalAI endpoint `POST /api/voice-profiles`. | Qwen3-TTS, OmniVoice and Pocket (bundled), ElevenLabs, Inworld |
| State | JSON files, a manifest and a cache | A SQLite database |
| Size of the Rust code | ≈ 19,000 lines | ≈ 76,000 lines |
| Tests | ≈ 440 Rust tests | ≈ 1,090 Rust tests, ≈ 350 TypeScript tests |

The figures come from the source of MVG that the maintainer supplied, and from mwpipe 1.18.0. This note uses
the README, `docs/SPEC.md` (all sections), `docs/OMNIVOICE-PERF.md` and the engine code of MVG. It does not use
`docs/CONTRACTS.md` (the command signatures and the SQLite schema of MVG).

## Where MVG does better or does more

### Audio and text

1. **Pronunciation dictionary.** A global list of case-insensitive replacements, with approximately 106
   Morrowind defaults (for example `Seyda Neen` → `Sayda Neen`). MVG applies it only to the text that the
   TTS service gets. The subtitle and the cache key do not change. mwpipe has no dictionary.
   - Each cloned voice can have its own rules, because different voices say different words incorrectly. A
     rule of a voice replaces the global rule with the same pattern, in the same position. Thus a longer rule
     (`Dagoth Ur`) stays before a shorter rule (`Dagoth`). Other rules of the voice come after the global rules.
   - The respellings have no hyphens: the engines read a hyphen as a word break.
   - A rule matches a whole word by default (`vivec` matches `Vivec's`, but not `vivecan`).
2. **Loudness.** MVG sets each clip to a peak of approximately −1 dBFS. It also gives all clips one format
   (mono, 44.1 kHz, 64 kbps) and removes the silence at the start and at the end. mwpipe keeps the MP3 of the
   server without a change. Thus the loudness can be different between voices and between models.
   - MVG took the target from the files of VoV: their peaks are at approximately −1 dBFS, but their loudness
     changes by more than 8 LU.
   - MVG uses peak normalization (one gain for each clip), not `loudnorm`. `loudnorm` caused artifacts in
     speech.
3. **More text cleanup.** MVG removes balanced spans of stage directions: `(...)`, `[...]`, `*...*`, `<...>`
   and `{...}`. It replaces `%Global` tokens with "this many". mwpipe removes `@` and `#`, and removes macros
   that it does not know (`src/voices/text.rs`).
   - **`%PCName` has two settings.** MVG replaces a name next to a comma with a form of address
     ("Greetings, %PCName." → "Greetings, friend."). It replaces a name in a sentence with another word
     ("like %PCName helped me" → "like you helped me"). If a setting is empty, MVG removes the name, as mwpipe
     does now.
   - **"a" and "an".** After a replacement, MVG corrects the article before it ("A %PCRace" → "An outlander").
   - A line that has only punctuation or digits (for example "........") is not sent: the TTS service makes
     silence or no audio.
4. **Emotion spans.** The user can tag a part of a line with an emotion. MVG makes each part with a different
   sample, then joins the parts and matches their loudness. It can also add laugh clips. A CLI
   (`vog-emotion`) lets an LLM agent add the tags. This feature is large and complex.

### Control of single lines

5. **Text overrides.** A table maps an original text to the text that the TTS service speaks. One entry
   changes all lines with that text.
6. **Preview and regenerate.** The user can listen to a voice with a test text, and can make one line again.
   A preview goes to a temporary file, not to the output. With mwpipe, the user must change the configuration
   or the cache.
7. **Make a filtered set again ("Clear Done").** The user selects lines with a filter (for example all Dark Elf
   men). MVG deletes their files and makes them again on the next run. Before it deletes, it shows the count
   and the lines. In mwpipe, the cache key has the model, the voice and the text. Thus a change of the voice
   in `voices.toml` makes the files again. But to make one race again with the same settings (for example
   after bad output), the user must find and delete the cache entries.
8. **The scope of a run.** The user can select the lines of a run by race, sex, speaker, plugin, dialogue type,
   text length, placeholder and status. "Unique dialogue only" selects the lines that one speaker says and that
   no other line repeats. MVG uses the same filter for the estimate and for the run. mwpipe has `plugins`,
   `greetings_only` and `limit` in `[lines]`.
9. **Changed lines are visible.** After a change of the load order or of a mod, MVG marks the changed lines
   ("Needs revoice"). A filter shows them. mwpipe makes them again (`regenerate_changed`), but does not show
   which lines changed.
10. **Filter by placeholder.** MVG records the tokens of each line in a bitmask. The user can then make again
    only the lines that a change of a placeholder text affects.

### Providers and cost

11. **Paid APIs.** ElevenLabs and Inworld, with a quota meter and a hard limit for the spend. When the credits
    stop during a run, the run continues with the other providers. The next run continues the lines that
    stay.
12. **Transcription of reference clips** with faster-whisper. MVG needs it, because the user can import any
    clip. mwpipe takes the text of a clip from the dialogue records. A transcription is better only if the
    words of the sound file and of the record are different. This can occur when a mod corrects the text of a
    line (for example Patch for Purists) but not its sound file, or when the voice actor did not read the text
    exactly. An incorrect transcript can make the clone worse. mwpipe has no data about how frequently this
    occurs.

### Distribution

13. **Export of a pack.** A folder for a mod manager, with `meta.ini` and an optional zip file. Before the
    export, MVG checks for missing files and for race folders whose names are different only in case.
    mwpipe writes `data=` folders for the installation of the user only.
14. **Backups** of the database, and a partial transfer of the data.

### OmniVoice speed

15. **A patched generation loop for OmniVoice.** MVG does not have its own runtime. It runs the Python package
    `omnivoice` 0.1.5 (PyTorch) in its own server (`engine/omnivoice_server.py`), with a subclass that replaces
    the generation loop (`engine/omnivoice_fork.py`). The analysis is in `docs/OMNIVOICE-PERF.md` of MVG. See
    [OmniVoice speed in MVG](#omnivoice-speed-in-mvg).

## Where mwpipe is better

- **Automation and reproducibility.** mwpipe runs without a person, in Docker, with pinned versions
  (ADR-0006, ADR-0016). It runs on a rented GPU (`scripts/runpod-localai.py`, ADR-0015).
- **The full chain.** mwpipe installs the collection and runs plox, delta_plugin and the other tools before
  the voices step.
- **Security.** mwpipe treats archives and the Nexus answers as untrusted and keeps each path inside its
  folder (`SECURITY.md`).
- **Code structure.** Small modules, rules for the module boundaries (`tests/architecture.rs`) and ADRs.
  MVG has very large files (`generator/run.rs` ≈ 6,000 lines, `db/schema.rs` ≈ 4,500 lines) and complex cache
  rules (for example a special case in the cache key for ElevenLabs).
- **Time estimate.** mwpipe measures the rate of the server. `scripts/voices-cost.py` gives the cost of a
  rented GPU. MVG counts the characters for the paid APIs only.
- **One TTS contract.** Each server with `POST /v1/audio/speech` works without a change to mwpipe. For the
  voice `original`, the method `localai` also needs `POST /api/voice-profiles` of LocalAI. The methods
  `directory` and `inline` need only `POST /v1/audio/speech`.
- **The cache key follows the reference clip.** For the voice `original`, the key has the hash of the
  reference, thus a new clip makes the files again. In MVG, a change of the clip, of its text or of the
  dictionary does not make the files again: the user must use "Clear Done".
- **The same filters for the speakers.** mwpipe also removes speakers by faction, class and cell
  (`src/voices/plan.rs`), and makes again the lines whose text a mod changed. MVG has no advantage here.

## Configuration file or database

MVG keeps all its data in SQLite because it is an interactive application:

- The user changes single lines in the user interface (tags, text overrides, "Clear Done", protection). MVG
  must keep these changes for each line. Tamriel Rebuilt alone gives approximately 558,000 lines.
- Each line has a state that the user cannot calculate again from the plugins: `done`, `protected`,
  `text_outdated`, `needs_retag`.
- The filters of the user interface (race, speaker, status, length) are SQL queries. The same query gives the
  table, the estimate and the run.
- One database keeps the voices, the dictionary and the profiles for all projects.

mwpipe calculates the plan again on each run, from the plugins and `voices.toml`. Its state for each line is
the cache (a file for each cache key) and the manifest. Both come from the plan, thus mwpipe needs no
database for them. The changes of this note do not change this:

- The dictionary, the text overrides and the rules for each voice are data that the user writes. They are
  lists, not a state for each line. They can be in text files. A long list can be in its own file (for example
  `config/pronunciation.toml`), and `voices.toml` gives its name.
- "Make a filtered set again" and the filters of a run are arguments of a command. They remove cache entries
  or select jobs of the plan. They keep no new state.
- Emotion spans are a list of tags for each text. A text file can keep them too, but a large set of tags is
  difficult to edit by hand. MVG gives a user interface and a CLI for this.

Text files are also easier to compare with `git diff`, and they agree with the use of mwpipe as a command in
Docker. A database becomes necessary only for a state for each line that mwpipe cannot calculate again, and
that the user changes interactively.

## OmniVoice speed in MVG

### The changes

The subclass makes three changes. MVG says that the mathematics do not change.

1. It splits the classifier-free guidance pass into two passes. The unconditional rows then have no padding to
   the length of the conditional rows. Each step processes approximately 30–45 % fewer tokens.
2. It calculates the output layers and the float32 conversion only for the target positions.
3. It calculates the scores of all items of a batch together, not one item after the other in Python. This
   removes approximately 10,000 small GPU operations for each batch of 32 lines.

A parity check (`engine/fork_parity_check.py`) compares the subclass with the package. With deterministic
settings on the CPU, the two give the same tokens. If the subclass fails, the server uses the package without
the subclass. The server also has a cache for the voice-clone prompts (32 entries). The Rust code sends the next
batch before the last batch is complete.

### The measurements of MVG

RTX 4080, 32 steps, the same inputs for each variant:

| Test | Package | Subclass | Speed-up |
| --- | --- | --- | --- |
| 18 lines of ≈ 115 characters | 28.1 s | 17.3 s | 1.61× |
| 8 lines of ≈ 640 characters | 64.8 s | 39.0 s | 1.66× |

Other results of the analysis:

- **Reference clips of 5–8 s, not 13–17 s.** MVG estimates 1.3–1.5× faster and a better clone. A test with
  mwpipe (LocalAI, `omnivoice-cpp-hq`, 2026-12-17) gives the same direction: a 6 s clip was approximately
  1.2 s faster for each text than a 13.5 s clip, with a small loss of quality.
- **The language.** MVG says that `language = "en"` gives slightly better audio, at no cost.
- **Batches.** The server makes 16–32 lines in one pass on the GPU. If a batch fails, the server makes its
  lines one at a time: an out-of-memory error or one bad line does not stop the other lines.
- **Two clips for each default voice.** The default voices of MVG have a short clip for OmniVoice and a long
  clip for Qwen3-TTS and Pocket. Thus the best length of a reference clip is different for each model.
- **Not done after the measurement:** CUDA graphs, a batched vocoder decode, and post-processing outside the
  lock of the GPU. Diffusion is ≈ 96 % of the time of a batch after the change.

### Effect on mwpipe

mwpipe uses LocalAI with `omnivoice-cpp-hq`: the C++ (ggml) backend, not the Python package. Thus the subclass
of MVG does not apply. The split guidance pass and the batched scores need a change in omnivoice-cpp
(upstream, or in a patched LocalAI image, which changes ADR-0016). Batches also need a change in the backend:
mwpipe sends one line in each request (`concurrency = 1`).

### Sections of SPEC.md with no finding for mwpipe

- §9A.2, §9A.5 and §17: the start and the stop of the bundled engines, the portable build for Windows and the
  progress of the database update. mwpipe uses an external TTS server and JSON files.
- §13: the import of the load order from MO2, `Morrowind.ini` or `openmw.cfg`, and the detection of a changed
  load order. mwpipe makes the load order itself and reads it again on each run. MVG also finds voice files in
  BSAs and in other mods; mwpipe already does this.
- §14 and §16: backups of the database, and a selective transfer. mwpipe has `voices export` and
  `voices import`. One idea from §16 is good practice for that transfer: a fixed list of the settings that are
  local to one computer (paths, engine settings), and that an import never changes.
- §15: the agent launcher for the emotion tags (see item 4).

## Possible changes for mwpipe

The rows are in the order of the work: small, medium, large. In each group, the row with the highest value
for the work is first.

| Change | Work | Notes |
| --- | --- | --- |
| A shorter default for `reference_seconds`: 6 | small | MVG and the test of 2026-12-17 agree. The maintainer makes the voices with 6 s now. |
| Send `language` to the TTS server | small | LocalAI 5.2.0 gives the value to omnivoice-cpp, and it changes the prompt of the model. `language` in `[tts]` is part of the cache key. |
| Pronunciation dictionary in `voices.toml` | small | Decide if a change of the dictionary changes the cache key. MVG does not put it in the key. |
| Remove stage directions; replace `%Global` | small | `src/voices/text.rs`, with an rstest table |
| Two settings for `%PCName` (address, in a sentence) and the correction of "a"/"an" | small | `src/voices/text.rs`. The default stays "remove". A new value changes the text, thus the cache key. |
| Rules of the dictionary for each voice | small | After the global dictionary. Keep the order of the global rules. |
| Text overrides (original text → spoken text) | small | In `voices.toml` or in a JSON file |
| Report of the changed lines | small | In the log or in a file in the state directory |
| Compare the transcript of a reference clip with a transcription | medium | First, do a check one time on a real load order (not a unit test): transcribe the clips of the references with `POST /v1/audio/transcriptions` of LocalAI, and compare the words with the records. Do this change only if the check finds many clips whose words are different. |
| Make a filtered set again (for example `voices forget --race "dark elf" --sex m`) | medium | Remove the cache entries of the selected lines. Show the count first, as a dry run. |
| More filters for the scope of a run: race, sex, speaker, text length, unique lines | medium | Use the same filter for the dry run and for the run |
| `voices preview`: one line, or the lines of one NPC | medium | Write to a temporary folder, not to `GeneratedVoices/` |
| Peak normalization | medium | ADR-0019: WAV from the server, one gain, one MP3 encoding with LAME. See [the audit of `rusty_mp3`](rusty-mp3-audit.md). |
| Export of a pack for a mod manager | medium | A folder with the files and `meta.ini`, for an installation without mwpipe. mwpipe distributes no audio (ADR-0011). |
| Split guidance pass, batched scores and batches in omnivoice-cpp | large | Outside mwpipe: a change in the backend. A patched image changes ADR-0016. |
| Emotion spans | large | See [Emotion spans in mwpipe](#emotion-spans-in-mwpipe) |

### Emotion spans in mwpipe

Emotion spans in mwpipe need these parts:

1. **The tags.** A file that gives, for an original text, the parts of the text and the emotion of each part.
   The key is the original text, as for the text overrides. A part must be in the text: if a mod changes the
   text, the step must find the tags that do not agree and log them.
2. **A voice for each emotion.** For the voice `original`, a reference clip for each voice and emotion. The
   game has some clips with emotion (for example the attack and flee shouts for "shouting"), but not for
   each emotion. For other voices, a voice of the server for each emotion.
3. **The audio.** The step sends each part to the TTS service with the voice of its emotion. Then it joins the
   parts: it decodes the MP3 files (`symphonia`), removes the silence, matches the loudness, adds a short
   silence between the parts, and encodes one MP3 file. This needs the same MP3 encoder as the peak
   normalization.
4. **The cache.** A cache key for each part (voice, emotion, text), and a key for the line from the keys of its
   parts. A line without tags keeps its current key.
5. **The tagging.** By hand in the file, or with an LLM and a small command that lists the texts that have no
   tags. MVG uses an agent with a CLI for this (§15 of its SPEC).

The work is large, and it needs an ADR for the encoder.

## Licence

MVG is under the AGPL-3.0. Use the ideas only. Do not copy its code or its data (for example the respellings in
`pronounce/defaults.rs`) into mwpipe.
