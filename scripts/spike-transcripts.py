#!/usr/bin/env python3
"""Spike of issue #100: compare the words of the reference clips with a transcript from LocalAI.

Usage: scripts/spike-transcripts.py URL [--dir DIR] [--model MODEL] [--key-name NAME] [--threshold WER]

URL is the address of LocalAI, for example https://<pod>-8080.proxy.runpod.net. DIR has the clips that
`./mwpipe.sh --dry-run voices` of the spike branch wrote (default ./references/spike): one <name>.wav and one
<name>.txt for each reference. The script sends each WAV clip to POST /v1/audio/transcriptions and compares the
words of the transcript with the words of the text file (word error rate, WER). LocalAI must have a
transcription model, for example a whisper model.

The key comes from the line NAME=key of secrets/tts_api_key (or TTS_KEY_FILE). Without --key-name, the script
sends no key.

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import json
import logging
import os
import re
import sys
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KEY_FILE = Path(os.environ.get("TTS_KEY_FILE", ROOT / "secrets" / "tts_api_key"))
# The proxy of RunPod (Cloudflare, error 1010) refuses the default User-Agent of urllib with HTTP 403.
USER_AGENT = "mwpipe-scripts/1"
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


def read_key(name: str) -> str:
    """The key of the line NAME=key of the key file."""
    try:
        lines = KEY_FILE.read_text().splitlines()
    except OSError as err:
        raise Stop(f"cannot read {KEY_FILE}: {err.strerror}") from err
    for line in lines:
        key, _, value = line.partition("=")
        if key.strip() == name and value.strip():
            return value.strip()
    raise Stop(f"{KEY_FILE} has no line {name}=key")


def transcribe(url: str, wav: bytes, model: str, language: str, key: str | None) -> str:
    """The transcript of a WAV clip from POST /v1/audio/transcriptions."""
    boundary = uuid.uuid4().hex
    parts = []
    for name, value in (("model", model), ("language", language)):
        parts.append(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"\r\n\r\n{value}\r\n'.encode())
    parts.append(
        f'--{boundary}\r\nContent-Disposition: form-data; name="file"; filename="clip.wav"\r\n'
        f"Content-Type: audio/wav\r\n\r\n".encode()
        + wav
        + b"\r\n"
    )
    parts.append(f"--{boundary}--\r\n".encode())
    headers = {"Content-Type": f"multipart/form-data; boundary={boundary}", "User-Agent": USER_AGENT}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    req = urllib.request.Request(
        url.rstrip("/") + "/v1/audio/transcriptions", data=b"".join(parts), method="POST", headers=headers
    )
    try:
        with urllib.request.urlopen(req, timeout=300) as resp:
            answer = json.loads(resp.read().decode("utf-8", "replace"))
    except urllib.error.HTTPError as err:
        raise Stop(f"LocalAI refused the transcription (HTTP {err.code})") from err
    except (urllib.error.URLError, OSError, ValueError) as err:
        raise Stop(f"no transcription from {url}: {err}") from err
    if not isinstance(answer, dict) or not isinstance(answer.get("text"), str):
        raise Stop("the answer of LocalAI has no text")
    return answer["text"]


def main() -> None:
    """Print the WER of each reference clip, then the number of clips with a WER above the threshold."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    parser = argparse.ArgumentParser(
        prog="spike-transcripts.py",
        description="Compare the words of the reference clips with a transcript from LocalAI (spike of #100).",
    )
    parser.add_argument("url", metavar="URL", help="the address of LocalAI")
    parser.add_argument("--dir", type=Path, default=Path("references/spike"), help="the clips (default: %(default)s)")
    parser.add_argument("--model", default="whisper-1", help="the transcription model (default: %(default)s)")
    parser.add_argument("--language", default="en", help="the language of the clips (default: %(default)s)")
    parser.add_argument("--key-name", help="the NAME of the line NAME=key in the key file")
    parser.add_argument(
        "--threshold", type=float, default=0.25, help="a WER above this value is a large difference (default: 0.25)"
    )
    parser.add_argument("-v", "--verbose", action="store_true", help="print the two texts of each large difference")
    args = parser.parse_args()

    clips = sorted(p for p in args.dir.glob("*.wav") if p.with_suffix(".txt").is_file())
    if not clips:
        LOG.error("%s has no pairs of <name>.wav and <name>.txt", args.dir)
        sys.exit(1)
    try:
        key = read_key(args.key_name) if args.key_name else None
        rates = []
        large = 0
        for n, clip in enumerate(clips, 1):
            LOG.info("clip %d of %d: %s", n, len(clips), clip.stem)
            text = clip.with_suffix(".txt").read_text(encoding="utf-8", errors="replace")
            transcript = transcribe(args.url, clip.read_bytes(), args.model, args.language, key)
            rate = wer(words(text), words(transcript))
            rates.append(rate)
            flag = rate > args.threshold
            large += flag
            print(f"{clip.stem:<40} WER {rate:6.1%}{'  large' if flag else ''}")
            if flag and args.verbose:
                print(f"  text:       {text.strip()}")
                print(f"  transcript: {transcript.strip()}")
    except Stop as err:
        LOG.error("%s", err)
        sys.exit(1)
    mean = sum(rates) / len(rates)
    print(f"clips: {len(rates)}, mean WER {mean:.1%}, large differences (WER > {args.threshold:.0%}): {large}")


if __name__ == "__main__":
    main()
