# Research note: compare the voices step with Morrowind Voice Generator

Status: research only. Date: 2026-12-19. This note records a comparison with a similar project. It makes no
decision. Write an ADR before a large change that comes from this note.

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
| TTS | Each server with `POST /v1/audio/speech` | Qwen3-TTS, OmniVoice and Pocket (bundled), ElevenLabs, Inworld |
| State | JSON files, a manifest and a cache | A SQLite database |
| Size of the Rust code | ≈ 19,000 lines | ≈ 76,000 lines |
| Tests | ≈ 440 Rust tests | ≈ 1,090 Rust tests, ≈ 350 TypeScript tests |

The figures come from the source of MVG that the maintainer supplied, and from mwpipe 1.18.0.

## Where MVG does better or does more

### Audio and text

1. **Pronunciation dictionary.** A global list of case-insensitive replacements, with approximately 106
   Morrowind defaults (for example `Seyda Neen` → `Sayda Neen`). MVG applies it only to the text that the
   TTS service gets. The subtitle and the cache key do not change. mwpipe has no dictionary.
2. **Loudness.** MVG sets each clip to a peak of approximately −1 dBFS. It also gives all clips one format
   (mono, 44.1 kHz, 64 kbps) and removes the silence at the start and at the end. mwpipe keeps the MP3 of the
   server without a change. Thus the loudness can be different between voices and between models.
3. **More text cleanup.** MVG removes balanced spans of stage directions: `(...)`, `[...]`, `*...*`, `<...>`
   and `{...}`. It replaces `%Global` tokens with "this many". mwpipe removes `@` and `#`, and removes macros
   that it does not know (`src/voices/text.rs`).
4. **Emotion spans.** The user can tag a part of a line with an emotion. MVG makes each part with a different
   sample, then joins the parts and matches their loudness. It can also add laugh clips. A CLI
   (`vog-emotion`) lets an LLM agent add the tags. This feature is large and complex.

### Control of single lines

5. **Text overrides.** A table maps an original text to the text that the TTS service speaks. One entry
   changes all lines with that text.
6. **Preview and regenerate.** The user can listen to a voice with a test text, and can make one line again.
   With mwpipe, the user must change the configuration or the cache.
7. **Changed lines are visible.** After a change of the load order or of a mod, MVG marks the changed lines
   ("Needs revoice"). A filter shows them. mwpipe makes them again (`regenerate_changed`), but does not show
   which lines changed.
8. **Filter by placeholder.** MVG records the tokens of each line in a bitmask. The user can then make again
   only the lines that a change of a placeholder text affects.

### Providers and cost

9. **Paid APIs.** ElevenLabs and Inworld, with a quota meter and a hard limit for the spend. When the credits
   stop during a run, the run continues with the other providers. The next run continues the lines that
   stay.
10. **Transcription of reference clips** with faster-whisper. mwpipe does not need this: it gets the text of
    a clip from the dialogue records.

### Distribution

11. **Export of a pack.** A folder for a mod manager, with `meta.ini` and an optional zip file. Before the
    export, MVG checks for missing files and for race folders whose names are different only in case.
    mwpipe writes `data=` folders for the installation of the user only.
12. **Backups** of the database, and a partial transfer of the data.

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
- **One TTS contract.** Each server with `POST /v1/audio/speech` works without a change to mwpipe.

## Possible changes for mwpipe

The order is by the value for the work.

| Change | Work | Notes |
| --- | --- | --- |
| Pronunciation dictionary in `voices.toml` | small | Decide if a change of the dictionary changes the cache key. MVG does not put it in the key. |
| Remove stage directions; replace `%Global` | small | `src/voices/text.rs`, with an rstest table |
| Text overrides (original text → spoken text) | small | In `voices.toml` or in a JSON file |
| Report of the changed lines | small | In the log or in a file in the state directory |
| `voices preview`: one line, or the lines of one NPC | medium | Write to a temporary folder, not to `GeneratedVoices/` |
| Peak normalization | medium | `symphonia` decodes MP3, but mwpipe needs an MP3 encoder. A new crate or ffmpeg needs an ADR (ADR-0011 says that the image has no ffmpeg). |
| Export of a pack for a mod manager | medium | Only if users want to share the files. mwpipe distributes no audio (ADR-0011). |
| Emotion spans | large | Not recommended now |

## Licence

MVG is under the AGPL-3.0. Use the ideas only. Do not copy its code or its data (for example the respellings in
`pronounce/defaults.rs`) into mwpipe.
