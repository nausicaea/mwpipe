#!/bin/sh
# start.sh BACKEND [ARGUMENT...]: the entrypoint of the TTS services in compose.yaml (ADR-0023). BACKEND is cuda, vulkan
# or cpu. It downloads the pinned OmniVoice model if it is missing or has a different SHA-256, and starts the audio.cpp
# server with each ARGUMENT. Without an ARGUMENT, the server uses flash attention (ADR-0027).
#
# TTS_HOST and TTS_PORT give the address of the server. gate.py uses them on a rented GPU (ADR-0024).
#
# OmniVoice has the licence CC-BY-NC 4.0. The 16-bit file (BF16) has the precision of the listening tests of mwpipe.
# To update the model, set the commit and the SHA-256 of the file from
# https://huggingface.co/api/models/audio-cpp/audio.cpp-gguf?blobs=true. A new model can change the voices.
set -eu
COMMIT=3992b70f14da9eea86d85097c0105619177096c2
SHA256=a5e0b148274f1bd719dd9e30b2d400671e587b0457a9c7e8840cfe7be94c5b62
FILE=omnivoice-bf16.gguf

backend="${1:?give the backend: cuda, vulkan or cpu}"
shift
model="${TTS_MODELS_DIR:-/app/models}/$FILE"
devices="${TTS_DEVICES_DIR:-/dev/dri}"

if [ "$backend" = vulkan ]; then
    usable=""
    for device in "$devices"/renderD*; do
        if [ -r "$device" ] && [ -w "$device" ]; then usable=1; fi
    done
    if [ -z "$usable" ]; then
        echo "The TTS server cannot use a GPU in $devices. Set RENDER_GID in .env (see .env.example)." >&2
        exit 1
    fi
fi

has_pinned_hash() {
    [ -f "$1" ] && [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$SHA256" ]
}

if ! has_pinned_hash "$model"; then
    echo "Download of the model $FILE (1.6 GB)" >&2
    curl -fsSL --proto '=https' --retry 3 -o "$model.part" \
        "https://huggingface.co/audio-cpp/audio.cpp-gguf/resolve/$COMMIT/OmniVoice-GGUF/$FILE"
    if ! has_pinned_hash "$model.part"; then
        rm -f "$model.part"
        echo "The download of $FILE does not have the pinned SHA-256 $SHA256" >&2
        exit 1
    fi
    mv "$model.part" "$model"
fi

# audio.cpp stops if it gets an option two times with different values. Thus the arguments of the user replace this one.
if [ $# -eq 0 ]; then
    set -- --session-option omnivoice.perf_mode=flash_attention
fi

# With more than one request at the same time, a request waits for the others. On a CPU, that is more than the 5 minutes of
# audio.cpp. 0: no limit. The client has its own limit.
exec "${TTS_SERVER:-/app/entrypoint.sh}" server --family omnivoice --task tts --model "$model" \
    --backend "$backend" --host "${TTS_HOST:-0.0.0.0}" --port "${TTS_PORT:-8080}" --no-ui --busy-timeout-ms 0 "$@"
