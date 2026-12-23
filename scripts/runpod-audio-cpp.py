#!/usr/bin/env python3
"""Make an audio.cpp pod on RunPod for the voices step, with a key that only mwpipe has.

Usage: scripts/runpod-audio-cpp.py [OPTIONS] GPU

GPU is the RunPod GPU type, for example "NVIDIA RTX A4000" (the ids of GET /v2/catalog/gpus). The script:

1. makes a random key, and a pod from the public audio.cpp image of compose.yaml (service tts-cuda). It sends
   docker/tts/start.sh, docker/tts/gate.py and the SHA-256 of the key with the request. Thus you need no template, no
   registry and no image of your own. With --wait, it waits until a GPU is free;
2. waits until audio.cpp accepts connections, and makes sure that the pod refuses a request without the key. If the pod
   accepts it, the script deletes the pod;
3. writes the key to secrets/tts_api_key (line NAME=key) and, if config/voices.toml has one endpoint on
   proxy.runpod.net, the endpoint of the new pod.

The RunPod API key comes from RUNPOD_API_KEY or secrets/runpod_api_key. The script writes no key to the terminal.

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import logging
import os
import re
import secrets
import sys
import time

from runpod_common import (INTERVAL, ROOT, TIMEOUT, RunPod, Stop, add_pod_options, check_pod_options, deploy, request,
                           runpod_key, write_endpoint, write_key)

# For tests.
SERVER_URL = os.environ.get("AUDIO_CPP_URL", "https://{pod}-8080.proxy.runpod.net")
IMAGE = re.compile(r"^\s*image: (ghcr\.io/0xshug0/audio\.cpp:\S+-cuda\d+@sha256:[0-9a-f]{64})$", re.MULTILINE)
# The CUDA version of the image: the driver of the host must support it.
MIN_CUDA = "12.9"
# The entrypoint writes the two files and starts the gate. -I: Python imports nothing from the current directory.
ENTRYPOINT = ('cd /tmp && printf %s "$MWPIPE_START" | base64 -d > start.sh && '
              'printf %s "$MWPIPE_GATE" | base64 -d > gate.py && unset MWPIPE_START MWPIPE_GATE && cd /app && '
              "exec python3 -I /tmp/gate.py sh /tmp/start.sh cuda "
              "--session-option omnivoice.perf_mode=flash_attention")
LOG = logging.getLogger("runpod-audio-cpp")


def pod_body(gpu: str, key: str) -> dict:
    """The request body for the pod. It has the SHA-256 of the key, not the key."""
    image = IMAGE.findall((ROOT / "compose.yaml").read_text())
    if len(image) != 1:
        raise Stop("compose.yaml must have one CUDA image of audio.cpp")

    def file(name: str) -> str:
        return base64.b64encode((ROOT / "docker" / "tts" / name).read_bytes()).decode()

    return {
        "image": image[0],
        "entrypoint": ["sh", "-c", ENTRYPOINT],
        "env": {
            "MWPIPE_START": file("start.sh"),
            "MWPIPE_GATE": file("gate.py"),
            "MWPIPE_TTS_KEY_SHA256": hashlib.sha256(key.encode()).hexdigest(),
        },
        "ports": ["8080/http"],
        "disk": 10,
        "gpu": {"id": gpu, "count": 1, "minCudaVersion": MIN_CUDA},
    }


def wait_for_server(base: str, key: str) -> None:
    """Wait until audio.cpp answers a request with the key."""
    LOG.info(f"waiting for audio.cpp on {base} (the start downloads the image and the model: some minutes)")
    start = time.monotonic()
    last = None
    while True:
        answer = request("GET", f"{base}/health", headers={"Authorization": f"Bearer {key}"})
        if answer.status == 200:
            return
        if answer.status == 401:
            raise Stop("the gate refuses the new key")
        if answer.status != last:
            text = "no connection" if answer.status == 0 else f"HTTP {answer.status}"
            LOG.info(f"audio.cpp is not ready: {text}{': ' + answer.reason() if answer.reason() else ''}")
            last = answer.status
        if time.monotonic() - start >= TIMEOUT:
            raise Stop(f"audio.cpp did not start in {TIMEOUT:g} seconds")
        time.sleep(INTERVAL)


def refuses_without_key(base: str) -> bool:
    """True if the pod answers 401 to a request without the key. Try again after an error of the network or the proxy."""
    for _ in range(5):
        answer = request("GET", f"{base}/v1/models")
        if answer.status != 0 and answer.status < 500:
            break
        time.sleep(INTERVAL)
    return answer.status == 401


def delete(runpod: RunPod, pod: str) -> None:
    """Delete the pod, and tell the user if this fails."""
    answer = runpod("DELETE", f"/v2/pods/{pod}")
    if answer.status in (200, 202, 204):
        LOG.error(f"deleted the pod {pod}")
    else:
        LOG.error(f"cannot delete the pod {pod} (HTTP {answer.status}): delete it NOW in the RunPod console")


def parse_args():
    """Parse and check the arguments. An error stops the script with exit code 2 before any request."""
    parser = argparse.ArgumentParser(
        prog="runpod-audio-cpp.py",
        description="Make an audio.cpp pod on RunPod for the voices step, with a key that only mwpipe has.",
        epilog="See the start of scripts/runpod-audio-cpp.py and docs/voices-rented-gpu.md.",
    )
    parser.add_argument("gpu", metavar="GPU", help='the RunPod GPU type, for example "NVIDIA RTX A4000"')
    add_pod_options(parser)
    args = parser.parse_args()
    check_pod_options(parser, args)
    return args


def main() -> None:
    """Do the steps of the script."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    args = parse_args()
    pod = None
    try:
        runpod = RunPod(runpod_key())
        key = secrets.token_urlsafe(32)
        pod = deploy(runpod, "audio-cpp", pod_body(args.gpu, key), args)
        base = SERVER_URL.replace("{pod}", pod)
        wait_for_server(base, key)
        if not refuses_without_key(base):
            delete(runpod, pod)
            pod = None
            raise Stop("the pod did not refuse a request without the key")
        write_key(args.name, key)
        write_endpoint(args.name, f"{base}/v1")
        LOG.info(f"audio.cpp on the pod {pod} is ready. RunPod charges for it until you stop it")
    except (Stop, KeyboardInterrupt) as err:
        if isinstance(err, Stop):
            LOG.error("%s", err)
        if pod:
            LOG.error(f"the pod {pod} still runs, and RunPod charges for it: read its log, then delete it")
        sys.exit(1 if isinstance(err, Stop) else 130)


if __name__ == "__main__":
    main()
