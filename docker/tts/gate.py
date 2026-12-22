#!/usr/bin/env python3
"""The access check for audio.cpp on a rented GPU (docs/voices-rented-gpu.md, ADR-0024).

Usage: gate.py COMMAND [ARGUMENT...]

audio.cpp has no key, and a pod has a public URL. This program starts COMMAND (start.sh) with audio.cpp on 127.0.0.1,
and it is the only program that listens for other computers:

- Each request needs the header "Authorization: Bearer KEY". The gate gets only the SHA-256 of the key
  (MWPIPE_TTS_KEY_SHA256). Without a correct SHA-256, it does not start.
- With the key, only the requests in ROUTES go to audio.cpp. The gate makes a new request: it copies the body and its
  type, but no other header.
- When audio.cpp stops, the gate stops with an error, and RunPod starts the pod again.

It uses only the standard library, because the image of audio.cpp has Python but no web server for this.
"""

from __future__ import annotations

import hashlib
import hmac
import http.client
import json
import os
import re
import signal
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROUTES = {("GET", "/health"), ("GET", "/v1/models"), ("POST", "/v1/audio/speech")}
MAX_BODY = 8 * 1024 * 1024  # a clip has at most 5 MiB
TIMEOUT = 600  # seconds for one answer of audio.cpp
# The ports are different only in the tests.
PORT = int(os.environ.get("GATE_PORT", "8080"))
SERVER_PORT = int(os.environ.get("GATE_SERVER_PORT", "8081"))


class Gate(BaseHTTPRequestHandler):
    """Answers one request, and then closes the connection."""

    protocol_version = "HTTP/1.1"
    server_version, sys_version = "gate", ""
    timeout = 30  # seconds for each read of a slow client
    key_hash = b""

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
            self.forward(self.rfile.read(length))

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
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)


def main() -> int:
    """Start the command and the gate. Return the exit code."""
    key_hash = os.environ.get("MWPIPE_TTS_KEY_SHA256", "")
    if not re.fullmatch("[0-9a-f]{64}", key_hash):
        print("gate: MWPIPE_TTS_KEY_SHA256 is not a SHA-256. The gate does not start without it.", file=sys.stderr)
        return 1
    Gate.key_hash = bytes.fromhex(key_hash)
    gate = ThreadingHTTPServer(("0.0.0.0", PORT), Gate)
    env = {**os.environ, "TTS_HOST": "127.0.0.1", "TTS_PORT": str(SERVER_PORT)}
    child = subprocess.Popen(sys.argv[1:], env=env)
    signal.signal(signal.SIGTERM, lambda *_: child.terminate())
    threading.Thread(target=gate.serve_forever, daemon=True).start()
    print(f"gate: listening on port {PORT}", file=sys.stderr, flush=True)
    code = child.wait()
    print(f"gate: the server stopped with code {code}", file=sys.stderr)
    return code if code > 0 else 1


if __name__ == "__main__":
    sys.exit(main())
