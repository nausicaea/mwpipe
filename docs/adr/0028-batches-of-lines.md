# ADR-0028: Send batches of lines to audio.cpp

- Status: Proposed
- Date: 2026-12-23

## Context

audio.cpp makes the requests for one model one after the other. Thus more requests at the same time do not use the GPU better.
But `POST /v1/tasks/batch` makes more lines in one pass on the GPU, also with different voices.

We made the same 32 lines (4 voices, 1 to 30 words, 155 s of audio) on rented RTX 5080 GPUs, with flash attention and 32 steps.
The times include the network:

| Requests at the same time | Lines in a request | CUDA | Vulkan |
| --- | --- | --- | --- |
| 1 | 1 | 31.0 s | |
| 2 | 1 | 15.3 s | 41.4 s |
| 4 | 1 | 13.9 s | 30.0 s |
| 8 | 1 | 13.8 s | |
| 2 | 2 | 13.2 s | |
| 2 | 4 | 12.1 s | 25.2 s |
| 3 | 4 | 12.0 s | |
| 1 | 8 | 14.8 s | |
| 2 | 8 | 12.5 s | 25.1 s |
| 2 | 16 | 13.9 s | |

- The largest effect is not the batch: with one request at a time, the GPU waits for the network.
- A batch gives the same voices: the mean similarity (WeSpeaker, 16 lines) was 0.809 without batches and 0.810 with them.
- On a CPU, a batch of 2 lines was not faster (36.5 s, and 34.2 s one at a time; one measurement with 4 steps).
- We did not measure the memory of the GPU. The two GPUs had 16 GB.

## Options

1. **Only more requests at the same time.** There is no new code.
2. **Batches in mwpipe**, with a setting for each server.
3. **A pipeline of audio.cpp** (`--pipeline`). It makes the lines one at a time, and has no HTTP route.

## Decision

We use option 2. `batch` in `[tts]` and `[[tts.servers]]` is the number of lines in one request, from 1 to 64. The default is
1, because only audio.cpp has this route. Thus an old `voices.toml` works as before. `config/voices.toml` sets
`concurrency = 2` and `batch = 4`, the smallest values with approximately the best time, for all backends.

- A line goes into a batch only if its clip is in the request (`method = "inline"` with `voice_ref`). mwpipe refuses a
  different configuration with a batch.
- If one line is bad, audio.cpp stops the full batch. Then mwpipe logs a warning and makes the lines one at a time. After two
  failed batches one after the other, a worker makes no more batches.
- `docker/tts/gate.py` permits the new route, with the same checks for each line. A request can have 32 MiB, not 8 MiB,
  because each line has its clip.
- `start.sh` removes the limit of 5 minutes of audio.cpp for a request that waits. On a CPU, two requests at the same time
  can wait longer. `timeout` of mwpipe stays the limit.

## Consequences

- Good: With a rented GPU, the 32 lines need 12 s, not 31 s.
- Good: All backends have the same settings.
- Bad: A batch needs more memory than one line. A small GPU can need `batch = 1`.
- Bad: The first voices come one line at a time, because a bad voice must give a clear error.
- Bad: The time of one line in a batch is not known. The estimate divides the time of the batch by the characters.
- Bad: A person with the key can use more memory of the pod than before.
