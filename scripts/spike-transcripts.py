#!/usr/bin/env python3
"""Spike of issue #100: compare the text of the voiced lines of the game with a transcript from LocalAI.

Usage: scripts/spike-transcripts.py URL [--dir DIR] [--threshold WER] [--no-backend-install] [-v]

URL is the address of LocalAI, for example https://<pod>-8080.proxy.runpod.net. DIR has the voiced lines that
`./mwpipe.sh --dry-run voices` of the spike branch wrote (default ./references/spike/lines): a fixed sample of the
voiced lines that a reference clip can use, from the data directories of openmw.cfg and their BSAs (not
GeneratedVoices/). For each line, <file>.mp3 is the file of the game and <file>.txt is the text that a reference
sends with it. lines.tsv gives the speaker of each file. The script:

1. signs in as the admin of LocalAI;
2. installs the pinned whisper backend and the pinned whisper model (MODEL), if LocalAI does not have them. With
   --no-backend-install, it installs no backend: it uses the whisper backend that LocalAI has, and the output
   names it (for example a backend that you installed from the gallery of LocalAI);
3. sends each MP3 file to POST /v1/audio/transcriptions and compares the words of the transcript with the words
   of the text file (word error rate, WER).

The pins make the test reproducible: the backend is an image digest of LocalAI v5.2.0, and LocalAI checks the
SHA-256 of the model file. The admin account comes from LOCALAI_ADMIN_EMAIL and LOCALAI_ADMIN_PASSWORD, or the
script asks for it (the values of the RunPod secrets localai_admin_email and localai_admin_password).

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import getpass
import json
import logging
import os
import re
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

# The proxy of RunPod (Cloudflare, error 1010) refuses the default User-Agent of urllib with HTTP 403.
USER_AGENT = "mwpipe-spike-transcripts"
INTERVAL = float(os.environ.get("SPIKE_INTERVAL", "5"))  # seconds between two checks of an install (tests: 0)
TIMEOUT = float(os.environ.get("SPIKE_TIMEOUT", "3600"))  # seconds until an install must be complete
# The whisper backend (whisper.cpp) of LocalAI v5.2.0 for CUDA 12, as the image (docker/localai/Dockerfile):
# docker.io/localai/localai-backends:v5.2.0-gpu-nvidia-cuda-12-whisper.
BACKEND = "whisper"
BACKEND_URI = (
    "docker.io/localai/localai-backends@sha256:668b49458e41ace6e580acd6f4df71fadcde14f6a0099c84f571bed0ddce38d9"
)
# The gallery entry "whisper-large-turbo" of LocalAI v5.2.0, with the base config and the model file pinned.
MODEL = "mwpipe-whisper-large-v3-turbo"
WHISPER_COMMIT = "5359861c739e955e79d9a303bcbc70fb988958b1"
MODEL_FILE = "ggml-large-v3-turbo.bin"
MODEL_REQUEST = {
    "url": "github:mudler/LocalAI/gallery/whisper-base.yaml@v5.2.0",
    "name": MODEL,
    "files": [
        {
            "filename": MODEL_FILE,
            "sha256": "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
            "uri": f"huggingface://ggerganov/whisper.cpp/{MODEL_FILE}@{WHISPER_COMMIT}",
        }
    ],
    "overrides": {"backend": BACKEND, "parameters": {"model": MODEL_FILE}},
}
# LocalAI installs a backend from an OCI image only with a signature policy of a backend gallery, if
# LOCALAI_REQUIRE_BACKEND_INTEGRITY is true. The galleries of LocalAI have no such policy for backends.
STRICT_HINT = (
    ". LocalAI on this pod has LOCALAI_REQUIRE_BACKEND_INTEGRITY=true. For the spike: remove the variable from "
    "the pod (or set it to false), restart the pod, and run this script again. The script installs the backend by "
    "its image digest. Then set the variable again and restart the pod: an installed backend continues to work. "
    "Or install a whisper backend in another way, and use --no-backend-install"
)
WORD = re.compile(r"[a-z0-9']+")
LOG = logging.getLogger("spike-transcripts")


class Stop(Exception):
    """An error that stops the script."""


def words(text: str) -> list[str]:
    """The words of a text, in lower case, without punctuation."""
    return [w.strip("'") for w in WORD.findall(text.lower()) if w.strip("'")]


def wer(expected: list[str], found: list[str]) -> float:
    """The word error rate: the edit distance of the word lists, divided by the number of expected words."""
    if not expected:
        return 0.0 if not found else 1.0
    row = list(range(len(found) + 1))
    for i, want in enumerate(expected, 1):
        prev, row[0] = row[0], i
        for j, got in enumerate(found, 1):
            prev, row[j] = row[j], min(row[j] + 1, row[j - 1] + 1, prev + (want != got))
    return row[-1] / len(expected)


class LocalAI:
    """A session of the admin account of LocalAI: it keeps the session cookie of the sign-in."""

    def __init__(self, base: str):
        self.base = base.rstrip("/")
        self.cookies: dict[str, str] = {}

    def send(self, method: str, path: str, data: bytes | None = None, kind: str = "application/json"):
        """Send a request, and return the HTTP status (0: no answer) and the JSON body (or None)."""
        headers = {"Accept": "application/json", "User-Agent": USER_AGENT}
        if data is not None:
            headers["Content-Type"] = kind
        if self.cookies:
            headers["Cookie"] = "; ".join(f"{k}={v}" for k, v in self.cookies.items())
        req = urllib.request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=300) as resp:
                status, body, answer = resp.status, resp.read(), resp.headers
        except urllib.error.HTTPError as err:
            status, body, answer = err.code, err.read(), err.headers
        except (urllib.error.URLError, OSError):
            return 0, None
        for cookie in answer.get_all("Set-Cookie") or []:
            name, _, value = cookie.split(";", 1)[0].strip().partition("=")
            self.cookies[name] = value
        try:
            return status, json.loads(body) if body else None
        except ValueError:
            return status, None

    def json(self, method: str, path: str, body=None):
        """Send a request with an optional JSON body."""
        return self.send(method, path, None if body is None else json.dumps(body).encode())

    def sign_in(self, email: str, password: str) -> None:
        """Sign in as the admin."""
        status, answer = self.json("POST", "/api/auth/login", {"email": email, "password": password})
        if status != 200:
            raise Stop(f"the admin sign-in failed (HTTP {status}). Use the values of the RunPod secrets")
        if not isinstance(answer, dict) or (answer.get("user") or {}).get("role") != "admin":
            raise Stop(f"{email} is not an admin of LocalAI")

    def wait(self, path: str, what: str) -> None:
        """Wait until the install job of `path` is complete. Stop at an error of the job."""
        start = time.monotonic()
        last = None
        while True:
            status, answer = self.json("GET", path)
            job = answer if status == 200 and isinstance(answer, dict) else {}
            if job.get("error"):
                hint = STRICT_HINT if "strict integrity" in str(job["error"]) else ""
                raise Stop(f"LocalAI did not install {what}: {job['error']}{hint}")
            if job.get("processed") and job.get("message") == "completed":
                LOG.info("installed %s", what)
                return
            message = job.get("message") or ("no answer" if status == 0 else f"HTTP {status}")
            if message != last:
                LOG.info("installing %s: %s", what, message)
                last = message
            if time.monotonic() - start >= TIMEOUT:
                raise Stop(f"LocalAI did not install {what} in {TIMEOUT:g} seconds")
            time.sleep(INTERVAL)

    def backends(self) -> list[dict]:
        """The installed backends."""
        status, answer = self.json("GET", "/backends")
        if status != 200 or not isinstance(answer, list):
            raise Stop(f"cannot read the backends (HTTP {status})")
        return [b for b in answer if isinstance(b, dict)]

    def find_backend(self) -> str:
        """Do not install a backend: find the installed whisper backend (the name or the alias "whisper", or a
        name that ends with "-whisper", for example cuda12-whisper of the gallery), and return its description."""
        for backend in self.backends():
            name, meta = str(backend.get("Name", "")), backend.get("Metadata") or {}
            if BACKEND in (name, meta.get("alias")) or name.endswith(f"-{BACKEND}"):
                source = [str(meta[k]) for k in ("uri", "digest") if meta.get(k)] or ["system backend"]
                found = f"{name} ({', '.join(source)})"
                LOG.info("the installed backend is %s", found)
                return found
        raise Stop(f"LocalAI has no {BACKEND} backend. Install it, or run the script without --no-backend-install")

    def ensure_backend(self) -> str:
        """Install the pinned whisper backend, and return its description. Replace a backend of the same name from
        another image."""
        installed = [b for b in self.backends() if b.get("Name") == BACKEND]
        if any((b.get("Metadata") or {}).get("uri") == BACKEND_URI for b in installed):
            LOG.info("the backend %s is installed from %s", BACKEND, BACKEND_URI)
            return BACKEND_URI
        if installed:
            LOG.info("the backend %s is from another image: removing it", BACKEND)
            status, _ = self.json("POST", f"/api/backends/system/delete/{BACKEND}")
            if status != 200:
                raise Stop(f"cannot remove the backend {BACKEND} (HTTP {status})")
        status, answer = self.json("POST", "/api/backends/install-external", {"uri": BACKEND_URI, "name": BACKEND})
        job = answer.get("jobID") if isinstance(answer, dict) else None
        if status != 200 or not job:
            raise Stop(f"LocalAI refused the install of the backend {BACKEND} (HTTP {status})")
        self.wait(f"/api/backends/job/{job}", f"the backend {BACKEND}")
        return BACKEND_URI

    def ensure_model(self) -> None:
        """Install the pinned whisper model."""
        status, answer = self.json("GET", "/v1/models")
        if status != 200 or not isinstance(answer, dict):
            raise Stop(f"cannot read the models (HTTP {status})")
        if any(isinstance(m, dict) and m.get("id") == MODEL for m in answer.get("data") or []):
            LOG.info("the model %s is installed", MODEL)
            return
        status, answer = self.json("POST", "/models/apply", MODEL_REQUEST)
        job = answer.get("uuid") if isinstance(answer, dict) else None
        if status != 200 or not job:
            raise Stop(f"LocalAI refused the install of the model {MODEL} (HTTP {status})")
        self.wait(f"/models/jobs/{job}", f"the model {MODEL}")

    def transcribe(self, mp3: bytes) -> str:
        """The transcript of an MP3 file from POST /v1/audio/transcriptions."""
        boundary = uuid.uuid4().hex
        fields = (("model", MODEL), ("language", "en"), ("temperature", "0"))
        parts = [
            f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode()
            for name, value in fields
        ]
        parts.append(
            f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="line.mp3"\r\n'
            "Content-Type: audio/mpeg\r\n\r\n".encode()
            + mp3
            + b"\r\n"
        )
        parts.append(f"--{boundary}--\r\n".encode())
        kind = f"multipart/form-data; boundary={boundary}"
        status, answer = self.send("POST", "/v1/audio/transcriptions", b"".join(parts), kind)
        if status != 200 or not isinstance(answer, dict) or not isinstance(answer.get("text"), str):
            raise Stop(f"no transcription from LocalAI (HTTP {status})")
        return answer["text"]


def speakers(folder: Path) -> dict[str, str]:
    """The speaker of each file, from lines.tsv (file, speaker, sound). An empty dict if the file is missing."""
    try:
        rows = (folder / "lines.tsv").read_text(encoding="utf-8").splitlines()[1:]
    except OSError:
        return {}
    return {row.split("\t")[0]: row.split("\t")[1] for row in rows if row.count("\t") >= 2}


def admin_account() -> tuple[str, str]:
    """The email and password of the admin account of LocalAI."""
    email = os.environ.get("LOCALAI_ADMIN_EMAIL") or input("LocalAI admin email (localai_admin_email): ").strip()
    password = os.environ.get("LOCALAI_ADMIN_PASSWORD") or getpass.getpass(
        "LocalAI admin password (localai_admin_password): "
    )
    return email, password


def main() -> None:
    """Print the WER of each voiced line, then the number of lines with a WER above the threshold."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    parser = argparse.ArgumentParser(
        prog="spike-transcripts.py",
        description="Compare the text of the voiced lines of the game with a transcript from LocalAI (spike of #100).",
    )
    parser.add_argument("url", metavar="URL", help="the address of LocalAI")
    parser.add_argument("--dir", type=Path, default=Path("references/spike/lines"), help="the lines (default: %(default)s)")
    parser.add_argument(
        "--threshold", type=float, default=0.25, help="a WER above this value is a large difference (default: 0.25)"
    )
    parser.add_argument(
        "--no-backend-install",
        action="store_true",
        help="install and remove no backend: use the whisper backend that LocalAI has (the output names it)",
    )
    parser.add_argument("-v", "--verbose", action="store_true", help="print the two texts of each large difference")
    args = parser.parse_args()

    clips = sorted(p for p in args.dir.glob("*.mp3") if p.with_suffix(".txt").is_file())
    if not clips:
        LOG.error("%s has no pairs of <file>.mp3 and <file>.txt", args.dir)
        sys.exit(1)
    speaker = speakers(args.dir)
    localai = LocalAI(args.url)
    rates = []
    large = 0
    try:
        localai.sign_in(*admin_account())
        backend = localai.find_backend() if args.no_backend_install else localai.ensure_backend()
        localai.ensure_model()
        print(f"model: {MODEL} ({MODEL_FILE} of ggerganov/whisper.cpp@{WHISPER_COMMIT}), backend: {backend}")
        for n, clip in enumerate(clips, 1):
            LOG.info("line %d of %d: %s", n, len(clips), clip.stem)
            text = clip.with_suffix(".txt").read_text(encoding="utf-8", errors="replace")
            transcript = localai.transcribe(clip.read_bytes())
            rate = wer(words(text), words(transcript))
            rates.append(rate)
            flag = rate > args.threshold
            large += flag
            print(f"{clip.stem:<40} {speaker.get(clip.stem, '?'):<24} WER {rate:6.1%}{'  large' if flag else ''}")
            if flag and args.verbose:
                print(f"  text:       {text.strip()}")
                print(f"  transcript: {transcript.strip()}")
    except Stop as err:
        LOG.error("%s", err)
        sys.exit(1)
    mean = sum(rates) / len(rates)
    print(f"lines: {len(rates)}, mean WER {mean:.1%}, large differences (WER > {args.threshold:.0%}): {large}")


if __name__ == "__main__":
    main()
