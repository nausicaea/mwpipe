# ADR-0023: Give an optional TTS server (audio.cpp) in `compose.yaml`

- Status: Accepted
- Date: 2026-12-22

## Context

The voices step needs a TTS server that clones voices. The example `voices.toml` was for LocalAI at `localhost`, which
the container cannot reach ([issue 131](https://github.com/nausicaea/mwpipe/issues/131)). LocalAI is a large general
server: its CUDA image and the backend for OmniVoice are a download of 5.5 GB. A new user must install it, install a
model and find the correct address.

OmniVoice gave the closest voices in the listening tests. Thus we compared small servers for this model (December 2026,
from their source code; the sizes are compressed, for amd64).

## Options

1. **LocalAI**, as before.
2. **[audio.cpp](https://github.com/0xShug0/audio.cpp)** 0.9.9 (C++, Apache-2.0). It has versioned images for CUDA
   (2.9 GB), Vulkan and CPU (0.3 GB), and programs for Windows and macOS. A request can contain the clip, but only as a
   JSON object.
3. **[omnivoice.cpp](https://github.com/ServeurpersoCom/omnivoice.cpp)** (C++, MIT), the engine of the LocalAI backend. It
   has no official image and no release tag. It keeps cloned voices in memory only, and needs a new cloning method.
4. **[omnivoice-open-tts](https://github.com/OpenTTSGroup/omnivoice-open-tts)** (Python). It works with
   `method = "directory"`, but its image is 7.2 GB and only for CUDA.
5. **[CrispASR](https://github.com/CrispStrobe/CrispASR)** (C++, MIT). It needs a consent field in each request with a
   clone, and it puts a watermark into the audio by default.

## Decision

We use option 2.

- `compose.yaml` has one service for each type of hardware: `tts-cuda`, `tts-vulkan` and `tts-cpu`. Each has a profile,
  thus Compose starts it only on request. All have the network name `tts`, thus the example `voices.toml` is correct for
  each of them.
- The images are pinned by digest. `docker/tts/start.sh` downloads the model from a fixed Hugging Face commit and checks
  its SHA-256. We use the 16-bit file (BF16), as in the listening tests. The Q8 file is only 0.3 GB smaller.
- `[cloning.fields]` accepts tables and lists, not only texts. The example uses `method = "inline"`.
- `compose.yaml` gives mwpipe the name `host.docker.internal` also on Linux, for a server on the host.
- mwpipe does not distribute the server or the model. The user downloads them from their projects.
- The defaults in the program stay (`method = "localai"`, `model = "omnivoice-cpp-hq"`). Old `voices.toml` files work as
  before. LocalAI stays for the rented GPU (ADR-0015, ADR-0016) and for the voice designer.

## Consequences

- Good: A new user starts one service and changes no address.
- Good: The server keeps no voice profiles. Thus the limit of 20 profiles and the groups of voices do not apply.
- Bad: audio.cpp is a different implementation from the one of the listening tests. Its voices need a test of their own.
- Bad: audio.cpp has no key. Do not publish its port.
- Bad: Docker on macOS cannot use the GPU. Mac users must start a server outside Docker.
- Bad: Renovate updates the images, but not the model. Its repository contains many other models and changes frequently.
- Bad: The licence of OmniVoice (CC-BY-NC) does not permit commercial use.
