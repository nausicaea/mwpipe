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
import json
import logging
import os
import re
import secrets
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
USER_EMAIL = "mwpipe@mwpipe.invalid"
# The proxy of RunPod (Cloudflare, error 1010) refuses the default User-Agent of urllib with HTTP 403.
USER_AGENT = "mwpipe-runpod-localai"
# The settings below are for tests.
API = os.environ.get("RUNPOD_API_URL", "https://api.runpod.io")
LOCALAI_URL = os.environ.get("LOCALAI_URL", "https://{pod}-8080.proxy.runpod.net")
INTERVAL = float(os.environ.get("RUNPOD_LOCALAI_INTERVAL", "20"))  # seconds between two checks
RETRY = float(os.environ.get("RUNPOD_LOCALAI_RETRY", "300"))  # seconds between two tries for a Community GPU
TIMEOUT = float(os.environ.get("RUNPOD_LOCALAI_TIMEOUT", "3600"))  # seconds until LocalAI must accept connections
KEY_FILE = Path(os.environ.get("TTS_KEY_FILE", ROOT / "secrets" / "tts_api_key"))
CONFIG = Path(os.environ.get("VOICES_CONFIG", ROOT / "config" / "voices.toml"))
ENDPOINT = re.compile(r'^\s*endpoint\s*=\s*"https://[a-z0-9]*-8080\.proxy\.runpod\.net/v1"', re.MULTILINE)
LOG = logging.getLogger("runpod-localai")
CAPACITY = re.compile(r"no longer any instances|not available|no available|capacity|could not be placed", re.I)


class Stop(Exception):
    """An error that stops the script with its message."""


class Answer:
    """The HTTP status (0: no answer), the JSON body (or None) and the headers of an answer."""

    def __init__(self, status: int, body: bytes, headers):
        self.status = status
        self.headers = headers
        try:
            self.json = json.loads(body) if body else None
        except ValueError:
            self.json = None

    def get(self, *path, default=None):
        value = self.json
        for key in path:
            if isinstance(value, dict):
                value = value.get(key)
            elif isinstance(value, list) and isinstance(key, int) and key < len(value):
                value = value[key]
            else:
                return default
        return default if value is None else value

    def reason(self) -> str:
        """The error text of the answer (RunPod: problem+json; LocalAI: "error")."""
        if not isinstance(self.json, dict):
            return ""
        texts = [self.json[k] for k in ("detail", "error", "message", "title") if isinstance(self.json.get(k), str)]
        texts = texts[:1] + [e for e in self.json.get("errors") or [] if isinstance(e, str)]
        return "; ".join(texts)[:300]

    def cookies(self) -> list[str]:
        """The "name=value" parts of the Set-Cookie headers."""
        get_all = getattr(self.headers, "get_all", None)
        return [c.split(";", 1)[0].strip() for c in (get_all("Set-Cookie") or [] if get_all else [])]


def request(method: str, url: str, body=None, headers: dict | None = None) -> Answer:
    """Send an HTTP request with an optional JSON body, and return the answer. A network error gives status 0."""
    data = None if body is None else json.dumps(body).encode()
    all_headers = {"Accept": "application/json", "User-Agent": USER_AGENT, **(headers or {})}
    if data is not None:
        all_headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, method=method, headers=all_headers)
    try:
        with urllib.request.urlopen(req, timeout=60) as resp:
            return Answer(resp.status, resp.read(), resp.headers)
    except urllib.error.HTTPError as err:
        return Answer(err.code, err.read(), err.headers)
    except (urllib.error.URLError, OSError):
        return Answer(0, b"", {})


class RunPod:
    """The RunPod API v2. Only these requests get the RunPod key."""

    def __init__(self, key: str):
        self._headers = {"Authorization": f"Bearer {key}"}

    def __call__(self, method: str, path: str, body=None) -> Answer:
        return request(method, API + path, body, self._headers)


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



def retry_later(answer: Answer) -> bool:
    """True if no GPU is free (400 with that reason) or RunPod had a short failure."""
    if answer.status == 400:
        return bool(CAPACITY.search(answer.reason()))
    return answer.status in (0, 429) or answer.status >= 500


def wait_for_queue(runpod: RunPod, queued: str) -> str:
    """Wait until RunPod deploys the queued pod, and return the ID of the pod."""
    LOG.info(f"no GPU is free: the pod waits in the queue of RunPod (queued pod {queued})")
    while True:
        answer = runpod("GET", f"/v2/queued-pods/{queued}")
        if answer.status != 200:
            raise Stop(f"cannot read the queued pod {queued} (HTTP {answer.status}): {answer.reason()}")
        status = answer.get("status")
        if status == "DEPLOYED" and answer.get("podId"):
            return answer.get("podId")
        if status != "QUEUED":
            raise Stop(f"the queued pod {queued} is {status}: {answer.get('failureReason', default='')}")
        time.sleep(INTERVAL)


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
    now = datetime.datetime.now(datetime.timezone.utc)
    body: dict = {
        "name": f"localai-{now:%Y%m%d-%H%M}",
        "templateId": args.template,
        "gpu": {"id": args.gpu, "count": 1},
        "cloud": args.cloud,
        "dataCenterIds": centers,
        "mounts": mounts,
    }
    if args.wait and args.cloud == "SECURE":
        body["queue"] = {}
    else:
        body["restarts"] = {"policy": "ON_FAILURE", "max": 2}
    if args.stop_after is not None:
        stop = now + datetime.timedelta(hours=args.stop_after)
        body["stopAt"] = stop.strftime("%Y-%m-%dT%H:%M:%SZ")
    while True:
        answer = runpod("POST", "/v2/pods", body)
        if answer.status == 201 and answer.get("id"):
            pod = answer.get("id")
            LOG.info(f"made the pod {pod} ({args.gpu}, {args.cloud}, {answer.get('dataCenterId', default='?')})")
            return pod
        if answer.status == 202 and answer.get("id"):
            pod = wait_for_queue(runpod, answer.get("id"))
            LOG.info(f"RunPod made the pod {pod}")
            return pod
        if args.wait and args.cloud == "COMMUNITY" and retry_later(answer):
            LOG.info(f"no {args.gpu} is free on Community Cloud: next try in {RETRY:g} seconds")
            time.sleep(RETRY)
            continue
        raise Stop(f"RunPod did not make the pod (HTTP {answer.status}): {answer.reason()}")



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



def write_key(name: str, key: str) -> None:
    """Write the line NAME=key to the key file (mode 600). The other lines stay."""
    KEY_FILE.parent.mkdir(parents=True, exist_ok=True)
    old = KEY_FILE.read_text().splitlines() if KEY_FILE.exists() else []
    lines = [line for line in old if line.split("=", 1)[0].strip() != name or "=" not in line]
    lines.append(f"{name}={key}")
    fd = os.open(KEY_FILE, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as file:
        file.write("\n".join(lines) + "\n")
    os.chmod(KEY_FILE, 0o600)
    LOG.info(f"wrote the key of {name} to {KEY_FILE}")


def write_endpoint(name: str, endpoint: str) -> None:
    """Write the endpoint to voices.toml if it has exactly one endpoint on proxy.runpod.net, else log it."""
    text = CONFIG.read_text() if CONFIG.is_file() else ""
    if len(ENDPOINT.findall(text)) == 1:
        CONFIG.write_text(ENDPOINT.sub(lambda _: f'endpoint = "{endpoint}"', text))
        LOG.info(f"wrote the endpoint {endpoint} to {CONFIG}")
    else:
        LOG.info(f'set the endpoint of the server {name} in {CONFIG}: endpoint = "{endpoint}"')
    if not re.search(rf'^\s*name\s*=\s*"{re.escape(name)}"', text, re.MULTILINE):
        LOG.info(f'the server needs name = "{name}" in voices.toml ([tts] or [[tts.servers]])')



def hours(text: str) -> float:
    """A number of hours more than 0 (argparse type)."""
    value = float(text)
    if not value > 0:
        raise ValueError(text)
    return value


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
    parser.add_argument("--cloud", choices=("COMMUNITY", "SECURE"), default="COMMUNITY",
                        help="the cloud type (default COMMUNITY)")
    parser.add_argument("--volume", type=int, default=20, metavar="GB",
                        help="the size of the pod volume at /data in GB (default 20). Not with --network-volume")
    parser.add_argument("--network-volume", metavar="ID",
                        help="use this network volume at /data (Secure Cloud): the pod goes to its data center")
    parser.add_argument("--wait", action="store_true",
                        help="if no GPU is free: on Secure Cloud, wait in the queue of RunPod; on Community Cloud, "
                             "try again each 5 minutes")
    parser.add_argument("--stop-after", type=hours, metavar="HOURS",
                        help="stop the pod automatically after this number of hours (for example 1.5). Not with "
                             "--wait on Secure Cloud")
    parser.add_argument("--name", default="runpod",
                        help="the name of the server in the key file and in voices.toml (default runpod)")
    parser.add_argument("--pod", metavar="ID", help="make no pod: set up LocalAI on this pod")
    args = parser.parse_args()

    if args.volume < 10:
        parser.error("--volume must be 10 GB or more")
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.name):
        parser.error("--name may have only letters, digits, '.', '_' and '-'")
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
        if args.wait and args.cloud == "SECURE" and args.stop_after is not None:
            parser.error("the queue of RunPod does not take --stop-after. Stop the pod yourself, or use "
                         "--stop-after without --wait")
    return args


def runpod_key() -> str:
    """The RunPod API key from RUNPOD_API_KEY or secrets/runpod_api_key."""
    key = os.environ.pop("RUNPOD_API_KEY", "").strip()
    file = ROOT / "secrets" / "runpod_api_key"
    if not key and file.is_file():
        key = file.read_text().strip()
    if not key:
        raise Stop("no RunPod API key: set RUNPOD_API_KEY, or put the key in secrets/runpod_api_key")
    return key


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
