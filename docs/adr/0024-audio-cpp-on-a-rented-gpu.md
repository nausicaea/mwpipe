# ADR-0024: Run audio.cpp on a rented GPU behind a small access check

- Status: Accepted
- Date: 2026-12-22

## Context

ADR-0015 gives a safe LocalAI pod on RunPod. Its preparation is long: the user builds an image of LocalAI (30 GB of disk
space), keeps it in a private registry, and makes two secrets and a template. The voices step now has a smaller server,
audio.cpp (ADR-0023).

A pod has a public URL. audio.cpp 0.9.9 has no key and no user accounts (from its source code). Its image with CUDA also has
routes that install and delete models and read files of the server. Its documentation says not to expose these to an
untrusted network. Thus a program before it must check each request.

The RunPod API can make a pod from a public image, without a template. The request can contain the entrypoint and
environment variables, and can have 100 KB.

## Options

1. **LocalAI only**, as before.
2. **An image with a web server** (for example Caddy) before audio.cpp. The web server is well tested, but the user must build
   an image and keep it in a registry, or mwpipe must publish an image with the CUDA libraries (ADR-0021).
3. **A web server that the pod downloads** at the start. It needs no image, but one more pinned program. The tests of mwpipe
   cannot check its rules, because they do not use the network.
4. **A small Python program** in the request to RunPod. The image of audio.cpp has Python.
5. **An SSH tunnel or a VPN**, without a public port. The image of audio.cpp has no SSH server, and the user must keep the
   tunnel open for hours.

## Decision

We use option 4. `scripts/runpod-audio-cpp.py` makes the pod from the pinned image of `compose.yaml`, and sends
`docker/tts/start.sh` and `docker/tts/gate.py` with the request.

- audio.cpp listens on `127.0.0.1`. Only the gate listens for other computers.
- The gate checks the key before it does all other things. It gets only the SHA-256 of a random key of 256 bits.
- The gate permits only `GET /health`, `GET /v1/models`, `POST /v1/audio/speech` and `POST /v1/tasks/batch`
  ([ADR-0028](0028-batches-of-lines.md)). It makes a new request for audio.cpp. Thus no header of the client comes to audio.cpp.
- audio.cpp can also read a clip from a file in the pod (`voice_ref` with a path). The gate permits only a clip in the
  request. It permits a fixed list of fields and makes a new JSON body from them.
- The scripts do not follow a redirect, because it could send a key to a different server.
- Without a correct SHA-256, the gate does not start. The script deletes a pod that does not refuse a request without the key.
- The LocalAI pod stays, for its other models. The two scripts share `scripts/runpod_common.py`.

## Consequences

- Good: The user needs only a RunPod API key. There is no image to build, no registry, no secret and no template.
- Good: The pod and the TTS server of `compose.yaml` have the same model and the same settings. mwpipe can use both at the
  same time.
- Good: The tests start the real gate and check each rule.
- Bad: mwpipe has its own code for access control. The Python documentation says that `http.server` does only basic
  security checks. The gate is small, and the proxy of RunPod is before it. The gate limits the time and the
  number of the connections, but a person without the key can still stop the service.
- Bad: Each pod downloads the image (2.9 GB) and the model (1.6 GB) again.
- Bad: The host must have a driver for CUDA 12.9 or later. When Renovate changes the image, `MIN_CUDA` in the script can need
  a change.
