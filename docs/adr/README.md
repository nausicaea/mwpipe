# Architecture decision records

This folder records the design decisions of mwpipe and the reasons for them. Each decision is one file (an
architecture decision record, ADR). Read the records before you propose a large change.

| ADR | Decision | Status |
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
| [0011](0011-voices-step.md) | Make voice files for Voices of Vvardenfell in an optional step, with a TTS service of the user | Accepted |

## Procedure: add a decision

1. Copy [template.md](template.md) to `NNNN-short-title.md`. Use the next free number.
2. Fill in the sections. Write in ASD-STE100 (Simplified Technical English).
3. Add a row to the table above.
4. Add the record in the same pull request as the change that it describes, if there is a change.

## Procedure: change a decision

1. Do not delete a record, and do not change its decision.
2. Write a new record for the new decision. In its "Status" section, write "Supersedes ADR NNNN".
3. In the old record, set the status to "Superseded by ADR MMMM". Update the table above.
