# Research note: an index for the scan of the voices step

Status: research only. Date: 2026-12-19. This note examines which parts of the scan an index or a cache can
make faster. It makes no decision. The section [Measurements](#measurements) gives the times of the spike of
ADR-0017 (2026-12-20).

## Question

The voices step calculates its plan again on each run (see
[Configuration file or database](morrowind-voice-generator.md#configuration-file-or-database)). Can mwpipe
keep an index of the most important data, so that the first part of a run is faster?

## The phases of the scan

`voice_jobs` in `src/pipeline/voices.rs` does these phases on each run:

| Phase | Work | Is an index useful? |
| --- | --- | --- |
| `read_load_order` (`src/voices/records.rs`) | Reads 11 record types of all plugins, one plugin after the other, with all CELL records. `TR_Mainland.esm` alone has more than 200 MB. | Not certain. The reader looks only for the record types that it needs. MVG reads `TR_Mainland.esm` in approximately 0.6 s with the same method (and with `rayon` in parallel). To load a serialized index can take almost as long as to read the plugins again. |
| `base_texts` (`src/voices/mod.rs`) | Reads `Morrowind.esm`, `Tribunal.esm`, `Bloodmoon.esm` (and Patch for Purists) a second time, to compare the texts. | No index is necessary. `read_load_order` reads these plugins already and can keep their texts. |
| `voice_index` (`src/voices/mod.rs`) | Lists the `Sound/Vo/AIV` folders and the file tables of the BSAs. | Probably not. It reads only file names. |
| `references` (`src/pipeline/voices/references.rs`) | Finds the clips, decodes the MP3 files (also from BSAs), resamples them and joins them into one WAV clip for each voice. With `unique_actors`, there are many voices. | Probably yes. The result changes only when the clips or the settings change. The cache key can be the list of clips, `reference_seconds`, and the size and time of the source files. |
| `apply` (`src/voices/generate.rs`) | Copies the files from the cache into `GeneratedVoices/`. | No. The manifest already prevents a second copy of the same file. |

## Recommended order

1. **Measure.** Log the time of each phase (`std::time::Instant`, at the `info` level). This change is small
   and has no risk. It shows if an index is necessary. MVG also measured first: the timing log was step 0 of
   its analysis of OmniVoice.
2. **Remove the second read of the base masters.** This needs no index and no invalidation.
3. **Cache the reference clips**, if the measurement shows that the decoding is slow.
4. **An index of the records**, only if `read_load_order` is still slow after that. A parallel read (`rayon`,
   a new crate) can be simpler than an index.

## Measurements

The spike of ADR-0017 (issue #100, not merged) logged the time of each phase. It ran three times with
`--dry-run` on the load order of the maintainer, with almost the same times (the table gives the second run;
the third run used `reference_seconds = 6`).
`apply` runs only without `--dry-run`: a `voices import` of an empty ZIP file measured it, because this command
runs `apply` without the TTS server. The load order is: 53 plugins, with `TR_Mainland.esm`, `Cyr_Main.ESM` and
`Sky_Main.ESM`. The load order has 20,231 lines with jobs (107,391 files) and 69 cloned voices.

| Phase | Time | Result |
| --- | --- | --- |
| `read_load_order` | 1.76 s | No index is necessary. |
| `references` | 2.43 s | 69 voices (1.98 s for 77 voices with 6 s references). No cache. The run has the unique characters already. Approximately 160 voices are possible, thus approximately 4 s. |
| `base_texts` | 0.35 s | Low value. The removal of the second read saves less than 0.4 s. |
| `voice_index` | 0.01 s | No change. |
| `plan` and `make_jobs` | 1.04 s | No change. This phase was not in the list above. |
| `apply` | 0.81 s, 5.13 s | No change. 0.81 s with no new file (7,072 files in `GeneratedVoices/`), 5.13 s with 46,927 files in `GeneratedVoices/` and 766 old files removed. |

The scan and `apply` take 6.4 s to 10.3 s. This is small, compared to the TTS work of hours. Thus the
spike gives no reason for an index, a cache of the references or a parallel read. Steps 2 to 4 of the recommended order are
not necessary for this load order.

## Costs of an index of the records

- **Invalidation.** The index must be valid for each plugin: its path, size and time. A change of the load
  order changes the result, because a later record replaces an earlier record.
- **A state file.** The index is a file in the cache or the state directory. Users run mwpipe again on old
  state (AGENTS.md), thus the index needs a version of its format, and mwpipe must read it again or ignore it
  after an update.
- **Errors.** An index that is not valid gives an incorrect plan without an error. A new read of the plugins
  cannot give this error.
