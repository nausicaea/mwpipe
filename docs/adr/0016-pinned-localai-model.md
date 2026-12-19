# ADR-0016: Pin the TTS model and its backend in the LocalAI image

- Status: Accepted
- Date: 2026-12-17

## Context

A rented GPU pod without a network volume (for example a RunPod Community pod) downloads the TTS model and its
backend at each start. The voices of a long run must stay the same over many pods. LocalAI 5.2.0 has these
properties (from its source):

- `LOCALAI_MODELS=omnivoice-cpp-hq` installs the gallery entry of that name. LocalAI reads the gallery from the
  master branch of LocalAI at each start. The entry can change its files, options and backend.
- The gallery entry of the backend `omnivoice-cpp` uses the image tag `latest-...`, which changes with each
  release of LocalAI.
- The model files come from the branch `main` of the Hugging Face repository. A SHA-256 check stops a changed
  file, but then the pod has no model.
- LocalAI uses a backend in `LOCALAI_BACKENDS_SYSTEM_PATH` and does not download it. A model in
  `LOCALAI_PRELOAD_MODELS_CONFIG` can give each file a Hugging Face commit (`@<commit>`) and its SHA-256.

## Options

1. Keep the gallery entry, and copy the network volume of a known pod to each new pod. The upload takes longer
   than the download from Hugging Face, and the versions are not written down.
2. Pin the gallery: `LOCALAI_GALLERIES` with a tag of LocalAI. The backend stays `latest`.
3. Put the backend of the same LocalAI version into the image, and install the model from a file of the image
   with a fixed Hugging Face commit and the SHA-256 of each file. Renovate updates the versions.

## Decision

We use option 3 (`docker/localai/Dockerfile` and `docker/localai/models.yaml`). The guard script stops if
`LOCALAI_MODELS` has `omnivoice-cpp-hq`, because the gallery entry would replace the pinned model and backend.
Renovate updates the base image, the backend and the base config of the model in one pull request, and the
Hugging Face commit in another. The workflow `renovate-hashes` sets the new SHA-256 values of the model files.

## Consequences

- Good: Each new pod has the same model, the same backend and thus the same voices.
- Good: An update of the model or the backend is a pull request that the maintainer can test first.
- Bad: The image is about 1.8 GB larger (the compressed backend).
- Bad: A backend `omnivoice-cpp` in `LOCALAI_BACKENDS_PATH` (for example on an old network volume) replaces the
  pinned backend. The guard script only writes a warning.
