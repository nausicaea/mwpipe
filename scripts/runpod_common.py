"""The code that the scripts for RunPod pods share: the RunPod API, the options for a pod, and the files of mwpipe.

Not a script: runpod-audio-cpp.py and runpod-localai.py import it. Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import datetime
import json
import logging
import os
import re
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# The proxy of RunPod (Cloudflare, error 1010) refuses the default User-Agent of urllib with HTTP 403.
USER_AGENT = "mwpipe-runpod"
# The settings below are for tests.
API = os.environ.get("RUNPOD_API_URL", "https://api.runpod.io")
INTERVAL = float(os.environ.get("RUNPOD_LOCALAI_INTERVAL", "20"))  # seconds between two checks
RETRY = float(os.environ.get("RUNPOD_LOCALAI_RETRY", "300"))  # seconds between two tries for a Community GPU
TIMEOUT = float(os.environ.get("RUNPOD_LOCALAI_TIMEOUT", "3600"))  # seconds until the server must accept connections
KEY_FILE = Path(os.environ.get("TTS_KEY_FILE", ROOT / "secrets" / "tts_api_key"))
CONFIG = Path(os.environ.get("VOICES_CONFIG", ROOT / "config" / "voices.toml"))
ENDPOINT = re.compile(r'^\s*endpoint\s*=\s*"https://[a-z0-9]*-8080\.proxy\.runpod\.net/v1"', re.MULTILINE)
LOG = logging.getLogger("runpod")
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


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Gives the redirect as an answer. urllib would send the keys in the headers to the new address."""

    def redirect_request(self, *_):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


def request(method: str, url: str, body=None, headers: dict | None = None) -> Answer:
    """Send an HTTP request with an optional JSON body, and return the answer. A network error gives status 0. The
    function does not follow redirects."""
    data = None if body is None else json.dumps(body).encode()
    all_headers = {"Accept": "application/json", "User-Agent": USER_AGENT, **(headers or {})}
    if data is not None:
        all_headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, method=method, headers=all_headers)
    try:
        with OPENER.open(req, timeout=60) as resp:
            return Answer(resp.status, resp.read(), resp.headers)
    except urllib.error.HTTPError as err:
        return Answer(err.code, err.read(), err.headers)
    except (urllib.error.URLError, OSError):
        return Answer(0, b"", {})


class RunPod:
    """The RunPod API v2. Only these requests get the RunPod key."""

    def __init__(self, key: str):
        self._headers = {"Authorization": f"Bearer {key}"}

    def __call__(self, method: str, path: str, body=None, headers: dict | None = None) -> Answer:
        return request(method, API + path, body, {**self._headers, **(headers or {})})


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


def deploy(runpod: RunPod, name: str, body: dict, args) -> str:
    """Make a pod with this request body and the options of add_pod_options, and return its ID. Wait in the queue or
    try again if --wait says so.

    If the answer of RunPod is lost, the pod can exist. The Idempotency-Key makes sure that a second request gives the
    same pod. RunPod does not accept this key with its queue."""
    now = datetime.datetime.now(datetime.timezone.utc)
    body = {"name": f"{name}-{now:%Y%m%d-%H%M}", "cloud": args.cloud, **body}
    if args.wait and args.cloud == "SECURE":
        body["queue"] = {}
        headers = {}
    else:
        headers = {"Idempotency-Key": str(uuid.uuid4())}
        body["restarts"] = {"policy": "ON_FAILURE", "max": 2}
    if args.stop_after is not None:
        stop = now + datetime.timedelta(hours=args.stop_after)
        body["stopAt"] = stop.strftime("%Y-%m-%dT%H:%M:%SZ")
    lost = 0
    while True:
        answer = runpod("POST", "/v2/pods", body, headers)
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
        if answer.status == 0 and headers and lost < 3:
            lost += 1
            LOG.info("RunPod did not answer: the script sends the same request again")
            time.sleep(INTERVAL)
            continue
        if answer.status == 0:
            raise Stop("RunPod did not answer. Look in the RunPod console: if there is a new pod, delete it")
        raise Stop(f"RunPod did not make the pod (HTTP {answer.status}): {answer.reason()}")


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


def add_pod_options(parser) -> None:
    """The options that all scripts for a pod have."""
    parser.add_argument("--cloud", choices=("COMMUNITY", "SECURE"), default="COMMUNITY",
                        help="the cloud type (default COMMUNITY)")
    parser.add_argument("--wait", action="store_true",
                        help="if no GPU is free: on Secure Cloud, wait in the queue of RunPod; on Community Cloud, "
                             "try again each 5 minutes")
    parser.add_argument("--stop-after", type=hours, metavar="HOURS",
                        help="stop the pod automatically after this number of hours (for example 1.5). Not with "
                             "--wait on Secure Cloud")
    parser.add_argument("--name", default="runpod",
                        help="the name of the server in the key file and in voices.toml (default runpod)")


def check_pod_options(parser, args) -> None:
    """Stop with exit code 2 if the options of add_pod_options are not correct."""
    if not re.fullmatch(r"[A-Za-z0-9._-]+", args.name):
        parser.error("--name may have only letters, digits, '.', '_' and '-'")
    if args.gpu and args.wait and args.cloud == "SECURE" and args.stop_after is not None:
        parser.error("the queue of RunPod does not take --stop-after. Stop the pod yourself, or use "
                     "--stop-after without --wait")


def runpod_key() -> str:
    """The RunPod API key from RUNPOD_API_KEY or secrets/runpod_api_key."""
    key = os.environ.pop("RUNPOD_API_KEY", "").strip()
    file = ROOT / "secrets" / "runpod_api_key"
    if not key and file.is_file():
        key = file.read_text().strip()
    if not key:
        raise Stop("no RunPod API key: set RUNPOD_API_KEY, or put the key in secrets/runpod_api_key")
    return key
