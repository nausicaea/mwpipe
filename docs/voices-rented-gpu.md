# A TTS server on a rented GPU

This page is a part of the [voices guide](voices-guide.md). There are two servers for a pod on RunPod:

| Server | Use | Preparation |
| --- | --- | --- |
| [audio.cpp](#audiocpp-on-a-rented-gpu) | The voices step with OmniVoice (recommended) | None: one script makes the pod |
| [LocalAI](#localai-on-a-rented-gpu) | Other models, for example for the [designed voices](voices-cloning.md#designed-voices) | An image in a private registry, two secrets and a template |

## audio.cpp on a rented GPU

`scripts/runpod-audio-cpp.py` makes a pod with the same server and the same model as the
[TTS server of `compose.yaml`](voices-guide.md#the-tts-server-of-composeyaml). It runs on your computer and needs Python 3.9
or later, and no other packages.

1. Make a RunPod API key with read and write access, and put it in `secrets/runpod_api_key`. Alternatively, set
   `RUNPOD_API_KEY`.
2. Run the script with the GPU type:

   ```sh
   scripts/runpod-audio-cpp.py --stop-after 8 "NVIDIA RTX A4000"
   scripts/runpod-audio-cpp.py --cloud SECURE --wait "NVIDIA GeForce RTX 4090"
   ```

3. Set the endpoint that the script shows in `config/voices.toml`, and the name of its key. Keep `model` and `[cloning]` of
   the example:

   ```toml
   [tts]
   endpoint = "https://<pod-id>-8080.proxy.runpod.net/v1"
   name = "runpod"
   ```

   For the next pod, the script changes this endpoint for you.
4. Run the voices step. Then delete the pod in the RunPod console. RunPod charges for a pod while it runs.

To use the pod and the TTS server of `compose.yaml` at the same time, give the pod as a
[second server](voices-guide.md#more-tts-servers) in `[[tts.servers]]`.

Each pod downloads the image and the model again, and gets a new key. The options `--cloud`, `--wait`, `--stop-after` and
`--name` are the same as for LocalAI (see [below](#procedure-make-the-pod-and-the-key-with-the-script)).

### How the pod protects audio.cpp

audio.cpp has no key, and a pod has a public URL. Thus audio.cpp listens only on `127.0.0.1` in the pod. A small program
before it, [`docker/tts/gate.py`](../docker/tts/gate.py), accepts the requests from the network:

- It answers HTTP 401 to each request without the key. The script makes a new random key for each pod. The pod gets only
  the SHA-256 of the key. If this value is missing, the pod does not start.
- With the key, it permits only the requests that mwpipe and the script need. The functions of audio.cpp that change
  models are not available. In a speech request and in each line of a batch, it
  permits only a fixed list of fields, and refuses the path of a file.
- It limits the time and the number of the connections.
- Before the script writes the key to `secrets/tts_api_key`, it makes sure that the pod refuses a request without the key.
  If the pod does not refuse it, the script deletes the pod.

RunPod and its proxy can read the requests: the key, the clips and the texts. On Community Cloud, the owner of the host can
also read them.

## LocalAI on a rented GPU

To use a pod with LocalAI, do these steps:

1. [Build the image](#procedure-build-the-image) one time.
2. [Prepare the RunPod template](#procedure-prepare-the-runpod-template) one time.
3. [Make the pod and the key with the script](#procedure-make-the-pod-and-the-key-with-the-script), or
   [make the key by hand](#procedure-make-the-key-by-hand).
4. Run the voices step, and stop the pod when it is complete.

## How the image protects LocalAI

You can rent a GPU for LocalAI, for example a pod on RunPod. The pod has a public URL. Thus you must make sure
that only your accounts can use LocalAI. Use the image of
[`docker/localai/`](../docker/localai) for this. mwpipe does not publish it
([ADR-0021](adr/0021-third-party-licences.md)). It is the LocalAI image with a guard script before the entrypoint.

LocalAI makes the first account that registers the admin, also when registration needs an invite. On a new
database, a stranger could register first. The guard script prevents this. Before LocalAI accepts connections
from other computers, the script does these steps:

1. It stops if `BOOTSTRAP_ADMIN_EMAIL` or `BOOTSTRAP_ADMIN_PASSWORD` is empty, not valid, or the text of a
   RunPod secret that does not exist.
2. It starts LocalAI on `127.0.0.1` only, with user authentication (`LOCALAI_AUTH=true`) and registration by
   invite only (`LOCALAI_REGISTRATION_MODE=invite`).
3. If LocalAI has no users, it registers the admin account with this email and password.
4. It signs in with this email and password. If the account is not an admin, it stops.
5. It starts LocalAI again on `LOCALAI_ADDRESS` (default `0.0.0.0:8080`), without the two variables.

Each start takes some seconds more because of these steps. On the first start, LocalAI also downloads the
model files of OmniVoice HQ (see the next section). If this takes more than 30 minutes, increase
`LOCALAI_GUARD_TIMEOUT` (seconds).

## The pinned model

The image always installs the same version of OmniVoice HQ (`omnivoice-cpp-hq`). Thus a new pod makes the same
voices as the last one:

- The backend `omnivoice-cpp` is in the image, with the LocalAI version of the image. LocalAI does not download
  the latest build of the backend.
- `docker/localai/models.yaml` gives the model files with a fixed Hugging Face commit and their SHA-256.
  LocalAI downloads them at each start if they are missing or different (`LOCALAI_PRELOAD_MODELS_CONFIG`).

Do not put `omnivoice-cpp-hq` in `LOCALAI_MODELS`: the gallery entry of LocalAI with that name changes with
the master branch of LocalAI. The guard script stops if `LOCALAI_MODELS` has it. You can put other models in
`LOCALAI_MODELS`.

If `LOCALAI_BACKENDS_PATH` already has a backend `omnivoice-cpp` (for example `cuda12-omnivoice-cpp` on a network
volume from an earlier pod), that backend replaces the backend of the image. The guard script writes a warning
to the log. Remove the folder of that backend to use the pinned version.

Renovate makes a pull request for a new LocalAI version (the base image, the backend and the base config of the
model together) and for a new commit of the model files. The workflow `renovate-hashes` adds the new SHA-256
values of the model files to that pull request. A new version can change the voices: test it on a pod before
you start a long run.

## Procedure: build the image

Keep the image in a private registry. It contains LocalAI and its CUDA backend, and mwpipe did not examine if you can
distribute all of its contents. You need approximately 30 GB of free disk space.

1. Build the image. For the tag, use the version in the `FROM` line of `docker/localai/Dockerfile`:

   ```sh
   docker build --platform linux/amd64 -t <registry>/<you>/mwpipe-localai:v5.2.0-gpu-nvidia-cuda-12 docker/localai
   ```

2. Push the image. Then make sure that the repository in the registry is private:

   ```sh
   docker push <registry>/<you>/mwpipe-localai:v5.2.0-gpu-nvidia-cuda-12
   ```

3. In the RunPod console, add the user name and an access token of the registry (**Container Registry Auth**). Use a
   token that can only read.

## Procedure: prepare the RunPod template

1. In the RunPod console, open **Secrets**.
2. Make the secret `localai_admin_email` with the email address of the admin account.
3. Make the secret `localai_admin_password` with the output of `openssl rand -base64 32`. The script accepts
   only letters, digits and `+/=._~-`, and 20 to 72 characters. LocalAI also refuses a password that is easy
   to guess. If LocalAI refuses the password, the log of the pod shows the reason.
4. Make a pod template with these settings:
   - Container image: `<registry>/<you>/mwpipe-localai:<tag>` (for example with the tag `v5.2.0-gpu-nvidia-cuda-12`),
     and the credentials of the registry.
   - HTTP port: `8080`. Do not expose other ports. Do not start SSH or Jupyter.
   - Volume mount path: `/data`.
   - Environment variables:

     ```text
     BOOTSTRAP_ADMIN_EMAIL={{ RUNPOD_SECRET_localai_admin_email }}
     BOOTSTRAP_ADMIN_PASSWORD={{ RUNPOD_SECRET_localai_admin_password }}
     LOCALAI_MODELS_PATH=/data/models
     LOCALAI_BACKENDS_PATH=/data/backends
     LOCALAI_CONFIG_DIR=/data/configuration
     LOCALAI_DATA_PATH=/data/state
     LOCALAI_ADDONS_ENABLED=false
     ```

5. Keep the template private.

## Storage for `/data`

Use a network volume of 15 GB or more for `/data`. OmniVoice HQ and its CUDA backend use about 6 GB. With a
second model, for example `qwen3-tts-cpp-1.7b-voicedesign` for the [designed
voices](voices-cloning.md#designed-voices), they use about 9 GB. A network volume keeps the models, the user database
and the voice profiles when you delete the pod. A template cannot attach a volume: select the network volume when you
make the pod, and mount it at `/data`.

- A network volume is in one data center. A pod with it can start only there. Select a data center that has
  free GPUs of the type that you want.
- A pod volume also works, but it stays on one host. If that host has no free GPU, the pod cannot start.
- Do not use a global volume for `/data`. It has no permission bits and no file locking. LocalAI cannot install
  its models there, and the SQLite user database can become damaged.

The first start downloads the models and the backends (about 10 minutes). The log of each start shows lines
such as `chown: changing ownership of '/data/...': Operation not permitted`. The network volume does not keep
the owner of a file, but LocalAI can write to it. You can ignore these lines.

Put all data folders under `/data`. On a pod volume, the entrypoint of LocalAI gives `/data` to the user of
LocalAI (uid 10001). LocalAI cannot write to a pod volume at another path, and then it does not start.

## Procedure: make the pod and the key with the script

`scripts/runpod-localai.py` does the steps of the next procedure for you. It runs on your computer and needs
Python 3.9 or later, and no other packages. It makes a pod from the template (or uses a pod that you give with
`--pod`), waits until LocalAI accepts connections, and then makes the account `mwpipe` (role `user`) and an API key
for it. It removes the account `mwpipe` of an earlier run, with its keys. Then it checks that the key gives the
models, writes the key to `secrets/tts_api_key` (the line `runpod=<key>`), and writes the endpoint of the pod to
`config/voices.toml`.

1. Make a RunPod API key with read and write access, and put it in `secrets/runpod_api_key`. Alternatively,
   set `RUNPOD_API_KEY`.
2. In `config/voices.toml`, set `name = "runpod"` (or give another name with `--name`), `model = "omnivoice-cpp-hq"`
   and `batch = 1` in `[tts]`, `method = "localai"` in `[cloning]`, and the [random seed](voices-guide.md#the-seed).
3. Run the script with the ID of the template and the GPU type:

   ```sh
   scripts/runpod-localai.py --template <template-id> "NVIDIA RTX A4000"
   scripts/runpod-localai.py --template <template-id> --wait --stop-after 24 "NVIDIA GeForce RTX 4090"
   scripts/runpod-localai.py --template <template-id> --cloud SECURE --network-volume <volume-id> "NVIDIA RTX A4000"
   scripts/runpod-localai.py --pod <pod-id>          # a pod that already runs, for example from the queue
   ```

4. Type the email and the password of the admin account when the script asks for them: the values of the
   secrets `localai_admin_email` and `localai_admin_password`. Alternatively, set `LOCALAI_ADMIN_EMAIL` and
   `LOCALAI_ADMIN_PASSWORD`.

The script makes a Community Cloud pod with a pod volume of 20 GB at `/data` (`--cloud`, `--volume`). Without a
network volume, each new pod downloads the models again and has a new user database. Thus run the script for
each new pod. With `--wait`, the script waits until a GPU is free: on Secure Cloud in the queue of RunPod, on
Community Cloud with a new try each 5 minutes. `--stop-after` stops the pod after the given hours; the queue of
RunPod does not accept it.

The script does not write a key or a password to the terminal or on a command line. On Community Cloud, the
owner of the host can read the container, its environment and `/data`. Use an admin password that you use for
nothing else.

## Procedure: make the key by hand

The admin account has all permissions. Do not give its password or its keys to mwpipe.

1. Start the pod. Wait until the log shows `localai-guard: starting LocalAI on 0.0.0.0:8080`.
2. Open `https://<pod-id>-8080.proxy.runpod.net` and sign in with the admin account.
3. Make an invite link, and register the account `mwpipe` with it. This account has the role `user`: it can
   make speech and voice profiles, but it cannot change models, backends or settings.
4. Sign in as `mwpipe`, and make an API key on the **API keys** page.
5. Put the key in `secrets/tts_api_key`, and set the endpoint in `config/voices.toml`:

   ```toml
   [tts]
   endpoint = "https://<pod-id>-8080.proxy.runpod.net/v1"
   ```

If the log shows `the email and password of BOOTSTRAP_ADMIN_* are not those of an admin account`, the pod does
not start LocalAI for other computers. Examine the secrets. If they are correct, another person registered first
on an old database: remove `/data/state/database.db`, and start the pod again.

Stop the pod when the step is complete. RunPod charges for a pod while it runs. To compare the cost of GPUs,
use `scripts/voices-cost.py` (see [Estimate the time and the cost](voices-guide.md#estimate-the-time-and-the-cost)).
