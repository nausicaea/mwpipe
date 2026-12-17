#!/usr/bin/env python3
"""Install audio.cpp voice-design models into LocalAI.

The script downloads each model from huggingface.co/audio-cpp/audio.cpp-gguf and writes a LocalAI model config
(YAML) for the audio-cpp backend.

Usage:
  scripts/import-voicedesign-models.py [options] [model ...]

Models (default: qwen3):
  qwen3     Qwen3-TTS 1.7B VoiceDesign (Q8_0, 2.8 GB) -> audio-cpp-qwen3-tts-voicedesign
  maya1     Maya1 (Q8_0, 4.0 GB)                   -> audio-cpp-maya1
  moss      MOSS-VoiceGenerator (BF16, 6.0 GB)     -> audio-cpp-moss-voicegen
  firered   FireRedTTS3-Instruct (Q8_0, 4.1 GB)    -> audio-cpp-fireredtts3-instruct

Qwen3-TTS VoiceDesign gave the most reliable voices in tests: clean, like a studio recording, and it did not
break down. Maya1 speaks only English. MOSS-VoiceGenerator often sounds like a noisy recording.
FireRedTTS3-Instruct breaks down easily.

Options:
  --models-dir DIR   LocalAI models folder (default: $LOCALAI_MODELS or ~/.localai/models)
  --backend NAME     LocalAI backend name (default: metal-audio-cpp on macOS, else audio-cpp)
  --force            Replace YAML files that exist
  --dry-run          Show what the script does, but do not change files
  -h, --help         Show this help

The script uses `hf download` if the Hugging Face CLI is installed, else its own download. Both continue a
download that stopped before. After the import, restart LocalAI if the models do not show in the model list.

Needs Python 3.9 or later, and no other packages.
"""

from __future__ import annotations

import argparse
import logging
import os
import platform
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO = "audio-cpp/audio.cpp-gguf"
BASE_URL = f"https://huggingface.co/{REPO}/resolve/main"

# key -> (LocalAI model name, file path in the repository, download size)
MODELS = {
    "qwen3": ("audio-cpp-qwen3-tts-voicedesign",
              "Qwen3-TTS-12Hz-1.7B-VoiceDesign-GGUF/qwen3-tts-12hz-1.7b-voicedesign-q8_0.gguf", "2.8 GB"),
    "maya1": ("audio-cpp-maya1", "Maya1-GGUF/maya1-q8_0.gguf", "4.0 GB"),
    "moss": ("audio-cpp-moss-voicegen",
             "MOSS-VoiceGenerator-GGUF/moss_voicegen_bf16_codec_f16_decode.gguf", "6.0 GB"),
    "firered": ("audio-cpp-fireredtts3-instruct", "FireRedTTS3-Instruct-GGUF/fireredtts3-instruct-q8_0.gguf",
                "4.1 GB"),
}
DEFAULT_SELECTION = ["qwen3"]
CHUNK = 1 << 20
LOG = logging.getLogger("import-voicedesign-models")

DONE = """
Done. Restart LocalAI if the new models do not show in the model list.
Test each model (replace <model>). Put the description in params.instruct, not in
"instructions": the audio-cpp backend of LocalAI sends "instructions" to some models
(Maya1, FireRedTTS3) with an option name that audio.cpp does not know.
For FireRedTTS3, also add "template_name":"voice_design","language":"English" to params.

  curl -s http://localhost:8080/v1/audio/speech \\
    -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \\
    -d '{"model":"<model>","input":"Hello there.","params":{"instruct":"Dark villain character, male voice in his 60s, low pitch, smooth timbre, slow pacing."}}' \\
    -o test.wav
"""


class Stop(Exception):
    """An error that stops the script with its message."""


def download(url: str, dest: Path, tries: int = 3) -> None:
    """Download url to dest. Continue a part that exists (HTTP Range), and try again after a failure."""
    dest.parent.mkdir(parents=True, exist_ok=True)
    for attempt in range(1, tries + 1):
        have = dest.stat().st_size if dest.exists() else 0
        req = urllib.request.Request(url, headers={"Range": f"bytes={have}-"} if have else {})
        try:
            with urllib.request.urlopen(req, timeout=60) as resp:
                mode = "ab" if have and resp.status == 206 else "wb"
                total = resp.headers.get("Content-Length")
                total = int(total) + (have if mode == "ab" else 0) if total else None
                done = have if mode == "ab" else 0
                with open(dest, mode) as file:
                    while True:
                        chunk = resp.read(CHUNK)
                        if not chunk:
                            break
                        file.write(chunk)
                        done += len(chunk)
                        if total and sys.stderr.isatty():
                            print(f"\r  {done / 1e9:.2f} of {total / 1e9:.2f} GB", end="", file=sys.stderr)
                if sys.stderr.isatty():
                    print(file=sys.stderr)
                return
        except urllib.error.HTTPError as err:
            if err.code == 416 and have:  # the file is already complete
                return
            if err.code < 500 or attempt == tries:
                raise Stop(f"cannot download {url}: HTTP {err.code}") from None
        except (urllib.error.URLError, OSError) as err:
            if attempt == tries:
                raise Stop(f"cannot download {url}: {err}") from None
        LOG.warning("the download stopped: try %d of %d", attempt + 1, tries)
        time.sleep(2 * attempt)


def yaml_text(backend: str, name: str, model_path: str) -> str:
    """The LocalAI model config of a model for the audio-cpp backend."""
    return (f"backend: {backend}\nknown_usecases:\n    - tts\nname: {name}\noptions:\n    - backend:best\n"
            f"parameters:\n    model: {model_path}\n")


def main(argv: list[str]) -> int:
    """Download the selected models and write their configs, and return the exit code."""
    logging.basicConfig(format="%(name)s: %(message)s", level=logging.INFO)
    parser = argparse.ArgumentParser(
        prog="import-voicedesign-models.py",
        description=__doc__.split("\n\n", 1)[1].split("\nUsage:", 1)[0].strip(),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="Models: " + ", ".join(f"{k} ({v[2]})" for k, v in MODELS.items()) + ". Default: qwen3.",
    )
    parser.add_argument("models", nargs="*", metavar="model", help="the models to install")
    parser.add_argument("--models-dir", type=Path,
                        default=Path(os.environ.get("LOCALAI_MODELS") or Path.home() / ".localai" / "models"),
                        help="LocalAI models folder (default: $LOCALAI_MODELS or ~/.localai/models)")
    parser.add_argument("--backend", default="metal-audio-cpp" if platform.system() == "Darwin" else "audio-cpp",
                        help="LocalAI backend name (default: metal-audio-cpp on macOS, else audio-cpp)")
    parser.add_argument("--force", action="store_true", help="replace YAML files that exist")
    parser.add_argument("--dry-run", action="store_true", help="show what the script does, but do not change files")
    args = parser.parse_args(argv)
    selection = args.models or DEFAULT_SELECTION
    unknown = [m for m in selection if m not in MODELS]
    if unknown:
        parser.error(f"unknown model: {', '.join(unknown)} (use --help)")
    if not args.models_dir.is_dir():
        parser.error(f"models folder not found: {args.models_dir} (use --models-dir)")
    hf = shutil.which("hf")

    try:
        for key in selection:
            name, repo_path, size = MODELS[key]
            model_path = f"audio-cpp/{repo_path}"
            print(f"==> {name} ({size})", flush=True)
            if hf:
                # hf puts the file at <local-dir>/<repo_path> and can continue a download.
                cmd = [hf, "download", REPO, repo_path, "--local-dir", str(args.models_dir / "audio-cpp")]
                if args.dry_run:
                    print("[dry-run] " + " ".join(cmd))
                elif subprocess.run(cmd, check=False).returncode != 0:
                    raise Stop(f"hf download of {repo_path} failed")
            elif args.dry_run:
                print(f"[dry-run] download {BASE_URL}/{repo_path} to {args.models_dir / model_path}")
            else:
                download(f"{BASE_URL}/{repo_path}", args.models_dir / model_path)

            yaml = args.models_dir / f"{name}.yaml"
            if yaml.exists() and not args.force:
                print(f"  Config exists, not changed: {yaml} (use --force to replace)")
            elif args.dry_run:
                print(f"[dry-run] write {yaml}")
            else:
                yaml.write_text(yaml_text(args.backend, name, model_path))
                print(f"  Config written: {yaml}")
    except Stop as err:
        LOG.error("%s", err)
        return 1
    except KeyboardInterrupt:
        return 130
    print(DONE, end="")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
