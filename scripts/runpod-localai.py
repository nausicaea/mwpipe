#!/usr/bin/env python3
"""Make a LocalAI pod on RunPod for the voices step, and make the key of mwpipe for it.

Usage: scripts/runpod-localai.py [OPTIONS] GPU
       scripts/runpod-localai.py [OPTIONS] --pod POD_ID

GPU is the RunPod GPU type, for example "NVIDIA RTX A4000" (the ids of GET /v2/catalog/gpus). The script:

1. makes a pod from the template (or, with --wait, waits until a GPU is free), or uses the pod of --pod;
2. waits until LocalAI accepts connections (the guard made the admin account, see docs/voices-rented-gpu.md);
3. signs in as the admin, removes the account `mwpipe` of an earlier run (with its API keys), makes an invite and
   the account `mwpipe` (role user), and makes an API key for it;
4. checks that the key gives the models, writes the key to secrets/tts_api_key (line NAME=key) and, if
   config/voices.toml has one endpoint on proxy.runpod.net, the endpoint of the new pod.

The RunPod API key comes from RUNPOD_API_KEY or secrets/runpod_api_key. The admin account comes from
LOCALAI_ADMIN_EMAIL and LOCALAI_ADMIN_PASSWORD, or the script asks for it: use the values of the RunPod secrets
localai_admin_email and localai_admin_password. The script writes no key or password to the terminal.

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import datetime
import getpass
import logging
import os
import re
import secrets
import sys
import time

from runpod_common import (INTERVAL, TIMEOUT, Answer, RunPod, Stop, add_pod_options, check_pod_options, deploy,
                           request, runpod_key, write_endpoint, write_key)

USER_EMAIL = "mwpipe@mwpipe.invalid"
# For tests.
LOCALAI_URL = os.environ.get("LOCALAI_URL", "https://{pod}-8080.proxy.runpod.net")
LOG = logging.getLogger("runpod-localai")


class Session:
    """A session of one LocalAI account: it keeps the session cookie of the sign-in."""

    def __init__(self, base: str):
        self.base = base
        self.cookies: dict[str, str] = {}

    def __call__(self, method: str, path: str, body=None) -> Answer:
        cookie = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        answer = request(method, self.base + path, body, {"Cookie": cookie} if cookie else {})
        for part in answer.cookies():
            name, _, value = part.partition("=")
            self.cookies[name] = value
        return answer


def make_pod(args, runpod: RunPod) -> str:
    """Make a pod from the template and return its ID. Wait in the queue or try again if --wait says so."""
    mounts: dict = {"persistent": {"size": args.volume, "path": "/data"}}
    centers: list = []
    if args.network_volume:
        answer = runpod("GET", f"/v2/network-volumes/{args.network_volume}")
        if answer.status != 200:
            raise Stop(f"cannot read the network volume {args.network_volume} (HTTP {answer.status}): "
                       f"{answer.reason()}")
        centers = [answer.get("dataCenter")]
        mounts = {"network": [{"volumeId": args.network_volume, "path": "/data"}]}
    body = {
        "templateId": args.template,
        "gpu": {"id": args.gpu, "count": 1},
        "dataCenterIds": centers,
        "mounts": mounts,
    }
    return deploy(runpod, "localai", body, args)


def wait_for_localai(base: str, pod: str) -> None:
    """Wait until LocalAI accepts connections with user authentication and an admin account (the guard is done)."""
    LOG.info(f"waiting for LocalAI on {base} (the first start downloads the models: about 10 minutes)")
    start = time.monotonic()
    last = None
    while True:
        answer = request("GET", f"{base}/api/auth/status")
        if answer.status == 200:
            if answer.get("authEnabled") is not True:
                raise Stop(f"LocalAI on {base} has no user authentication: stop the pod")
            if answer.get("hasUsers") is True:
                return
        if answer.status != last:
            # each new answer once, so that a refusal does not look like a slow start
            text = "no connection" if answer.status == 0 else f"HTTP {answer.status}"
            LOG.info(f"LocalAI is not ready: {text}{': ' + answer.reason() if answer.reason() else ''}")
            last = answer.status
        if time.monotonic() - start >= TIMEOUT:
            raise Stop(f"LocalAI did not start in {TIMEOUT:g} seconds: look at the log of the pod {pod}")
        time.sleep(INTERVAL)


def make_key(base: str, email: str, password: str) -> str:
    """Make the account mwpipe (role user) again with the admin account, and return a new API key of it."""
    admin = Session(base)
    answer = admin("POST", "/api/auth/login", {"email": email, "password": password})
    if answer.status != 200:
        raise Stop(f"the admin sign-in failed (HTTP {answer.status}): {answer.reason()}. Use the values of the "
                   "RunPod secrets")
    if answer.get("user", "role") != "admin":
        raise Stop(f"{email} is not an admin of LocalAI")

    answer = admin("GET", "/api/auth/admin/users")
    if answer.status != 200:
        raise Stop(f"cannot read the users (HTTP {answer.status}): {answer.reason()}")
    for user in answer.get("users", default=[]):
        if isinstance(user, dict) and user.get("email") == USER_EMAIL:
            answer = admin("DELETE", f"/api/auth/admin/users/{user.get('id')}")
            if answer.status != 200:
                raise Stop(f"cannot remove the old account {USER_EMAIL} (HTTP {answer.status}): {answer.reason()}")
            LOG.info(f"removed the old account {USER_EMAIL} and its API keys")

    answer = admin("POST", "/api/auth/admin/invites", {"expiresInHours": 1})
    if answer.status != 201 or not answer.get("code"):
        raise Stop(f"cannot make an invite (HTTP {answer.status}): {answer.reason()}")
    invite = answer.get("code")

    user = Session(base)
    body = {"email": USER_EMAIL, "password": secrets.token_hex(32), "name": "mwpipe", "inviteCode": invite}
    answer = user("POST", "/api/auth/register", body)  # the password is used once, and not kept
    if answer.status != 201 or answer.get("user", "role") != "user":
        raise Stop(f"cannot make the account {USER_EMAIL} (HTTP {answer.status}): {answer.reason()}")

    answer = user("POST", "/api/auth/api-keys", {"name": f"mwpipe {datetime.date.today()}"})
    if answer.status != 201 or not answer.get("key"):
        raise Stop(f"cannot make the API key (HTTP {answer.status}): {answer.reason()}")
    return answer.get("key")


def parse_args():
    """Parse and check the arguments. An error stops the script with exit code 2 before any request."""
    parser = argparse.ArgumentParser(
        prog="runpod-localai.py",
        description="Make a LocalAI pod on RunPod for the voices step, and make the key of mwpipe for it.",
        epilog="See the start of scripts/runpod-localai.py and docs/voices-rented-gpu.md.",
    )
    parser.add_argument("gpu", nargs="?", metavar="GPU", help='the RunPod GPU type, for example "NVIDIA RTX A4000"')
    parser.add_argument("--template", default=os.environ.get("RUNPOD_TEMPLATE_ID"),
                        help="the pod template (or RUNPOD_TEMPLATE_ID). Needed for a new pod")
    parser.add_argument("--volume", type=int, default=20, metavar="GB",
                        help="the size of the pod volume at /data in GB (default 20). Not with --network-volume")
    parser.add_argument("--network-volume", metavar="ID",
                        help="use this network volume at /data (Secure Cloud): the pod goes to its data center")
    add_pod_options(parser)
    parser.add_argument("--pod", metavar="ID", help="make no pod: set up LocalAI on this pod")
    args = parser.parse_args()

    if args.volume < 10:
        parser.error("--volume must be 10 GB or more")
    if args.pod is not None:
        if not re.fullmatch(r"[a-z0-9]+", args.pod):
            parser.error("--pod must be the ID of a pod")
        if args.gpu:
            parser.error("give a GPU or --pod, not both")
    else:
        if not args.gpu:
            parser.error("give a GPU type or --pod")
        if not args.template:
            parser.error("a new pod needs --template (or RUNPOD_TEMPLATE_ID)")
        if args.network_volume and args.cloud != "SECURE":
            parser.error("a network volume needs --cloud SECURE")
    check_pod_options(parser, args)
    return args


def admin_account() -> tuple[str, str]:
    """The email and the password of the LocalAI admin from the environment, else from a prompt."""
    email = os.environ.pop("LOCALAI_ADMIN_EMAIL", "")
    password = os.environ.pop("LOCALAI_ADMIN_PASSWORD", "")
    try:
        if not email:
            print("LocalAI admin email (secret localai_admin_email): ", end="", file=sys.stderr, flush=True)
            email = sys.stdin.readline().strip()
        if not password:
            password = getpass.getpass("LocalAI admin password (secret localai_admin_password): ")
    except (EOFError, OSError):
        pass
    if not email or not password:
        raise Stop("the admin account needs an email and a password (LOCALAI_ADMIN_EMAIL, LOCALAI_ADMIN_PASSWORD)")
    return email, password


def main() -> None:
    """Do the steps of the script."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    args = parse_args()
    try:
        runpod = RunPod(runpod_key())
        email, password = admin_account()
        pod = args.pod or make_pod(args, runpod)
        base = LOCALAI_URL.replace("{pod}", pod)
        wait_for_localai(base, pod)
        key = make_key(base, email, password)
        answer = request("GET", f"{base}/v1/models", headers={"Authorization": f"Bearer {key}"})
        if answer.status != 200:
            raise Stop(f"the new key does not give the models (HTTP {answer.status}): {answer.reason()}")
        models = ", ".join(m.get("id", "?") for m in answer.get("data", default=[]) if isinstance(m, dict))
        write_key(args.name, key)
        write_endpoint(args.name, f"{base}/v1")
        LOG.info(f"LocalAI on the pod {pod} is ready. Models: {models}")
    except Stop as err:
        LOG.error("%s", err)
        sys.exit(1)
    except KeyboardInterrupt:
        sys.exit(130)


if __name__ == "__main__":
    main()
