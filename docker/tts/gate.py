#!/usr/bin/env python3
"""The access check for audio.cpp on a rented GPU (docs/voices-rented-gpu.md, ADR-0024).

Usage: gate.py COMMAND [ARGUMENT...]

audio.cpp has no key, and a pod has a public URL. This program starts COMMAND (start.sh) with audio.cpp on 127.0.0.1,
and it is the only program that listens for other computers:

- Each request needs the header "Authorization: Bearer KEY". The gate gets only the SHA-256 of the key
  (MWPIPE_TTS_KEY_SHA256). Without a correct SHA-256, it does not start.
- With the key, only the requests in ROUTES go to audio.cpp. The gate makes a new request, without the headers of the
  client. For speech, it makes a new JSON body from the permitted fields. This applies also to each line of a batch
  (BATCH). The clip must be in the request: audio.cpp also accepts the path of a file in the pod, but the gate does not.
- A client has a limited time to send its request, and the number of connections has a limit.
- When audio.cpp stops, the gate stops with an error, and RunPod starts the pod again.

It uses only the standard library, because the image of audio.cpp has Python but no web server for this.
"""

from __future__ import annotations

import hashlib
import hmac
import http.client
import io
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SPEECH = "/v1/audio/speech"
BATCH = "/v1/tasks/batch"
ROUTES = {("GET", "/health"), ("GET", "/v1/models"), ("POST", SPEECH), ("POST", BATCH)}
# The fields of a speech request with a text, a number or a boolean. "voice_ref" has its own check.
FIELDS = {"model", "input", "voice", "response_format", "language", "reference_text", "instruct", "instructions",
          "speed", "speaking_rate", "seed", "temperature", "top_k", "top_p", "max_tokens", "max_steps", "repetition_penalty",
          "guidance_scale", "num_inference_steps"}
# The same for one line of a batch. "voice_ref" and "options" have their own checks.
LINE_FIELDS = {"text", "language", "reference_text"}
MAX_BODY = 32 * 1024 * 1024  # a clip has at most 5 MiB, and each line of a batch has its clip
MAX_LINES = 64  # the lines of a batch
TIMEOUT = 600  # seconds for one answer of audio.cpp
BODY_TIME = 90  # seconds for the complete body, with the key
# The settings below are different only in the tests.
MAX_CONNECTIONS = int(os.environ.get("GATE_MAX_CONNECTIONS", "500"))
HEADER_TIME = float(os.environ.get("GATE_HEADER_TIME", "10"))  # seconds for all data of a client without the key
HOST = os.environ.get("GATE_HOST", "0.0.0.0")
PORT = int(os.environ.get("GATE_PORT", "8080"))
SERVER_PORT = int(os.environ.get("GATE_SERVER_PORT", "8081"))


class Refused(Exception):
    """A speech request that the gate does not permit."""


def check_fields(fields: dict, permitted: set) -> None:
    """Refuse a field that is not in `permitted`, a value that is not simple, and a clip that is not in the request."""
    for name, value in fields.items():
        if name == "voice_ref":
            if not (isinstance(value, dict) and set(value) == {"type", "data"} and value["type"] == "base64"
                    and isinstance(value["data"], str)):
                raise Refused('voice_ref must be {"type": "base64", "data": "..."}: the gate does not permit a path')
        elif name not in permitted:
            raise Refused(f"the gate does not permit the field {name[:40]!r}")
        elif not isinstance(value, (str, int, float)):
            raise Refused(f"the field {name} must be a text, a number or a boolean")


def check_batch(body: dict) -> None:
    """Refuse a batch with a field that a line must not have, or with too many lines."""
    if set(body) != {"model", "requests"} or not isinstance(body["model"], str):
        raise Refused("a batch must have only the fields model and requests")
    lines = body["requests"]
    if not (isinstance(lines, list) and 1 <= len(lines) <= MAX_LINES and all(isinstance(x, dict) for x in lines)):
        raise Refused(f"requests must be a list of 1 to {MAX_LINES} objects")
    for line in lines:
        options = line.get("options", {})
        if not isinstance(options, dict) or "voice_ref" in options:
            raise Refused("options must be an object without voice_ref")
        check_fields(options, FIELDS)
        check_fields({name: value for name, value in line.items() if name != "options"}, LINE_FIELDS)


def new_body(path: str, data: bytes) -> bytes:
    """A new JSON body with only the permitted fields. Thus audio.cpp cannot read the data in a different way."""
    try:
        body = json.loads(data)
    except (ValueError, RecursionError):
        raise Refused("the body is not JSON") from None
    if not isinstance(body, dict):
        raise Refused("the body is not a JSON object")
    if path == BATCH:
        check_batch(body)
    else:
        check_fields(body, FIELDS)
    try:
        return json.dumps(body, allow_nan=False).encode()
    except ValueError:
        raise Refused("a number in the body is not correct") from None


class Limited(io.RawIOBase):
    """Reads from a socket until a time: a client that sends one byte after the other cannot go on without an end."""

    def __init__(self, connection, seconds: float):
        self.connection = connection
        self.end = time.monotonic() + seconds

    def readable(self) -> bool:
        return True

    def readinto(self, buffer) -> int:
        left = self.end - time.monotonic()
        if left <= 0:
            raise TimeoutError("the client is too slow")
        self.connection.settimeout(left)
        return self.connection.recv_into(buffer)


class Gate(BaseHTTPRequestHandler):
    """Answers one request, and then closes the connection."""

    protocol_version = "HTTP/1.1"
    server_version, sys_version = "gate", ""
    key_hash = b""

    def setup(self):
        super().setup()
        self.rfile.close()
        self.input = Limited(self.connection, HEADER_TIME)
        self.rfile = io.BufferedReader(self.input)

    def parse_request(self) -> bool:
        # HTTP/0.9 has no headers, thus no key
        return super().parse_request() and self.request_version != "HTTP/0.9"

    def do_GET(self):
        self.answer()

    def do_POST(self):
        self.answer()

    def answer(self):
        lengths = self.headers.get_all("Content-Length") or ["0"]
        known = len(lengths) == 1 and re.fullmatch("[0-9]{1,9}", lengths[0]) and "Transfer-Encoding" not in self.headers
        length = int(lengths[0]) if known else MAX_BODY + 1
        if length > MAX_BODY:
            self.refuse(413, "the request has no correct length, or it is too large")
        elif not self.has_key():
            self.discard(length)
            self.refuse(401, "the key is missing or not correct")
        elif (self.command, self.path) not in ROUTES:
            self.discard(length)
            self.refuse(404, "the gate does not permit this request")
        else:
            self.input.end = time.monotonic() + BODY_TIME
            body = self.rfile.read(length)
            try:
                self.forward(new_body(self.path, body) if self.command == "POST" else b"")
            except Refused as err:
                self.refuse(400, str(err))

    def has_key(self) -> bool:
        values = self.headers.get_all("Authorization") or []
        scheme, _, key = values[0].partition(" ") if len(values) == 1 else ("", "", "")
        digest = hashlib.sha256(key.encode("utf-8", "surrogateescape")).digest()
        return scheme.lower() == "bearer" and hmac.compare_digest(digest, self.key_hash)

    def discard(self, length: int):
        """Read the body, but do not keep it: without this, the client can lose the answer."""
        while length > 0:
            part = self.rfile.read(min(length, 65536))
            if not part:
                return
            length -= len(part)

    def forward(self, body: bytes):
        connection = http.client.HTTPConnection("127.0.0.1", SERVER_PORT, timeout=TIMEOUT)
        try:
            headers = {"Content-Type": "application/json"} if body else {}
            connection.request(self.command, self.path, body or None, headers)
            answer = connection.getresponse()
            status, kind, data = answer.status, answer.getheader("Content-Type"), answer.read()
        except (OSError, http.client.HTTPException):
            # mwpipe sends a request again after a 503
            self.refuse(503, "audio.cpp does not answer: it starts, or it stopped")
            return
        finally:
            connection.close()
        self.send(status, kind or "application/octet-stream", data)

    def refuse(self, status: int, message: str):
        self.send(status, "application/json", json.dumps({"error": message}).encode())

    def send(self, status: int, kind: str, data: bytes):
        self.close_connection = True
        self.connection.settimeout(30)
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)


class Server(ThreadingHTTPServer):
    """A thread for each connection, with a limit."""

    request_queue_size = 128

    def __init__(self, address):
        super().__init__(address, Gate)
        self.places = threading.BoundedSemaphore(MAX_CONNECTIONS)

    def process_request(self, request, client_address):
        if not self.places.acquire(blocking=False):
            self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self.places.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.places.release()


def main() -> int:
    """Start the command and the gate. Return the exit code."""
    key_hash = os.environ.get("MWPIPE_TTS_KEY_SHA256", "")
    if not re.fullmatch("[0-9a-f]{64}", key_hash):
        print("gate: MWPIPE_TTS_KEY_SHA256 is not a SHA-256. The gate does not start without it.", file=sys.stderr)
        return 1
    Gate.key_hash = bytes.fromhex(key_hash)
    gate = Server((HOST, PORT))
    env = {**os.environ, "TTS_HOST": "127.0.0.1", "TTS_PORT": str(SERVER_PORT)}
    child = subprocess.Popen(sys.argv[1:], env=env)
    signal.signal(signal.SIGTERM, lambda *_: child.terminate())
    threading.Thread(target=gate.serve_forever, daemon=True).start()
    print(f"gate: listening on {HOST}:{gate.server_port}", file=sys.stderr, flush=True)
    code = child.wait()
    print(f"gate: the server stopped with code {code}", file=sys.stderr)
    return code if code > 0 else 1


if __name__ == "__main__":
    sys.exit(main())
