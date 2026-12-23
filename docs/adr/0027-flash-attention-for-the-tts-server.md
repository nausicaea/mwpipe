# ADR-0027: Use flash attention in the TTS server with CUDA

- Status: Proposed
- Date: 2026-12-23

## Context

The voices step makes many thousands of lines, thus the time for one line is important. audio.cpp 0.9.9 has a setting for
OmniVoice that uses the flash attention of ggml (`omnivoice.perf_mode=flash_attention`). Its default is `off`, which its
documentation calls the exact-safe path.

The [benchmark of audio.cpp](https://github.com/0xShug0/audio.cpp/blob/v0.9.9/docs/reports/omnivoice_concurrency_benchmark.md)
gives these times for one request with BF16 weights, on an RTX 4090 with 16 steps and Bengali text:

| Words | `off` | `flash_attention` |
| --- | --- | --- |
| 5 | 132 ms | 108 ms |
| 15 | 197 ms | 157 ms |
| 30 | 416 ms | 296 ms |

We measured the same setting on a rented RTX 3090, with the image and the model of mwpipe, 32 steps and English text. The
times are medians of 4 voices and include the network:

| Words | `off` | `flash_attention` |
| --- | --- | --- |
| 2 | 0.92 s | 0.91 s |
| 14 | 1.23 s | 1.05 s |
| 24 | 1.44 s | 1.26 s |
| 43 | 2.11 s | 1.65 s |

Two speaker encoders (WeSpeaker and ReDimNet2+) compared the 16 cloned lines of each setting with the original voices. The
mean similarity changed by 0.004 or less. A different seed changed it by 0.013 or less.

`docker/tts/start.sh` ignored all arguments after the backend. Thus a user could not set an option of audio.cpp.

## Options

1. **Keep the default** of audio.cpp.
2. **Set the option in `start.sh`.** audio.cpp stops if it gets the same option two times with different values. Thus a user
   could not set a different value.
3. **Set the option in `command` of `compose.yaml`**, and give all arguments of `start.sh` to audio.cpp.

## Decision

We use option 3, for `tts-cuda` and for the pod of `scripts/runpod-audio-cpp.py`. A test makes sure that the two have the
same arguments. `tts-vulkan` and `tts-cpu` keep the default, because we have no measurements for them.

## Consequences

- Good: Each line is faster with CUDA.
- Good: A user can replace the options in `compose.override.yaml`.
- Bad: The audio can be a little different from the audio without flash attention. The cache key does not contain this
  setting, thus the files in the cache stay.
- Bad: The speaker encoders measure only the voice. They do not find a wrong word or a wrong intonation.
