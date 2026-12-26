# Architecture decision records

An ADR records one important decision, the context and the consequences. Read the records before you
propose a large change.

## Procedure: add an ADR

1. Copy `0000-template.md`. Give the file the next number and a short name.
2. Write the context, the options and the decision. Set the status to "Proposed".
3. Add a row to the index below.
4. Add the ADR in the same pull request as the change that it describes.
5. When the maintainer accepts the pull request, set the status to "Accepted".

Do not change an accepted decision. If a decision changes, write a new ADR. Then set the status of the old
ADR to "Superseded by ADR-NNNN".

## Index

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-run-tools-as-subprocesses.md) | Run the post-processing tools as subprocesses | Accepted |
| [0002](0002-keep-mwpipe.md) | Keep mwpipe, and do not replace it with an existing mod manager | Accepted |
| [0003](0003-do-not-use-umo.md) | Do not use umo | Accepted |
| [0004](0004-no-navmesh-generation.md) | Do not generate navigation meshes | Accepted |
| [0005](0005-no-dependency-resolution.md) | Do not resolve dependencies between mods | Accepted |
| [0006](0006-pinned-versions.md) | Use pinned mod versions, and do not check for updates | Accepted |
| [0007](0007-keep-clean-and-delta-skip.md) | Keep `--clean`, and do not merge cells and dialogue with delta_plugin | Accepted |
| [0008](0008-keep-plox.md) | Keep plox, and do not replace it with libloot | Accepted |
| [0009](0009-module-boundaries.md) | Make the module boundaries clear, and do not use the full DDD patterns | Accepted |
| [0010](0010-pinned-mlox-rules.md) | Pin the mlox rules of plox to a commit | Accepted |
| [0011](0011-voices-step.md) | Make voice files for Voices of Vvardenfell in an optional step | Accepted (the step in `run` superseded by ADR-0013, the output directory by ADR-0014) |
| [0012](0012-record-architecture-decisions.md) | Record the architecture decisions in the MADR format | Accepted |
| [0013](0013-voices-command.md) | Make the voices step a command of its own | Accepted |
| [0014](0014-voices-by-source.md) | Put the voice files of each source plugin into a data directory of its own | Accepted |
| [0015](0015-localai-admin-guard.md) | Make the admin account of a rented LocalAI before LocalAI accepts connections | Accepted (the publication of the image superseded by ADR-0021) |
| [0016](0016-pinned-localai-model.md) | Pin the TTS model and its backend in the LocalAI image | Accepted |
| [0017](0017-voices-improvements-from-mvg.md) | Improve the voices step with the results of the comparison with MVG | Accepted |
| [0018](0018-voices-text-rules.md) | Prepare the spoken text with rules in voices.toml, and put the result in the cache key | Accepted |
| [0019](0019-voices-peak-normalization.md) | Normalize the peak of the voice files, and encode them one time with LAME | Accepted (open question answered by ADR-0021) |
| [0020](0020-report-on-stdout.md) | Write the reports on stdout (as tables or JSON) and the log on stderr | Accepted |
| [0021](0021-third-party-licences.md) | Obey the licences of the software in the images, and publish its source code | Accepted |
| [0022](0022-test-the-voice-designer-with-node.md) | Keep the voice designer in one HTML file, and test it with Node.js | Accepted |
| [0023](0023-audio-cpp-as-default-tts-server.md) | Give an optional TTS server (audio.cpp) in `compose.yaml` | Accepted |
| [0024](0024-audio-cpp-on-a-rented-gpu.md) | Run audio.cpp on a rented GPU behind a small access check | Accepted |
| [0025](0025-silence-after-the-reference.md) | Add silence at the end of each reference clip | Accepted |
| [0026](0026-voices-filters-and-forget.md) | Use the same filters for voices generate, preview and forget | Accepted (one more filter in ADR-0029) |
| [0027](0027-flash-attention-for-the-tts-server.md) | Use flash attention in the TTS server | Accepted |
| [0028](0028-batches-of-lines.md) | Send batches of lines to audio.cpp | Accepted |
| [0029](0029-voices-keyword-and-limit.md) | Add the flags --keyword and --limit to the voices commands | Accepted |
| [0030](0030-cmu-symbols-in-the-dictionary.md) | Use CMU symbols for exact sounds in the pronunciation dictionary | Accepted |
