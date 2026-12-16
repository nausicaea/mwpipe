#!/usr/bin/env bash
# Install audio.cpp voice-design models into LocalAI.
#
# The script downloads each model from huggingface.co/audio-cpp/audio.cpp-gguf
# and writes a LocalAI model config (YAML) for the audio-cpp backend.
#
# Usage:
#   ./import-voicedesign-models.sh [options] [model ...]
#
# Models (default: qwen3):
#   qwen3     Qwen3-TTS 1.7B VoiceDesign (Q8_0, 2.8 GB) -> audio-cpp-qwen3-tts-voicedesign
#   maya1     Maya1 (Q8_0, 4.0 GB)                   -> audio-cpp-maya1
#   moss      MOSS-VoiceGenerator (BF16, 6.0 GB)     -> audio-cpp-moss-voicegen
#   firered   FireRedTTS3-Instruct (Q8_0, 4.1 GB)    -> audio-cpp-fireredtts3-instruct
#
# Qwen3-TTS VoiceDesign gave the most reliable voices in tests: clean, like a studio recording, and it did
# not break down. Maya1 speaks only English. MOSS-VoiceGenerator often sounds like a noisy recording.
# FireRedTTS3-Instruct breaks down easily.
#
# Options:
#   --models-dir DIR   LocalAI models folder (default: $LOCALAI_MODELS or ~/.localai/models)
#   --backend NAME     LocalAI backend name (default: metal-audio-cpp on macOS, else audio-cpp)
#   --force            Replace YAML files that exist
#   --dry-run          Show what the script does, but do not change files
#   -h, --help         Show this help
#
# After the import, restart LocalAI if the models do not show in the model list.

set -euo pipefail

REPO="audio-cpp/audio.cpp-gguf"
BASE_URL="https://huggingface.co/${REPO}/resolve/main"

# key | LocalAI model name | file path in the repository | download size
MODELS=(
  "qwen3|audio-cpp-qwen3-tts-voicedesign|Qwen3-TTS-12Hz-1.7B-VoiceDesign-GGUF/qwen3-tts-12hz-1.7b-voicedesign-q8_0.gguf|2.8 GB"
  "maya1|audio-cpp-maya1|Maya1-GGUF/maya1-q8_0.gguf|4.0 GB"
  "moss|audio-cpp-moss-voicegen|MOSS-VoiceGenerator-GGUF/moss_voicegen_bf16_codec_f16_decode.gguf|6.0 GB"
  "firered|audio-cpp-fireredtts3-instruct|FireRedTTS3-Instruct-GGUF/fireredtts3-instruct-q8_0.gguf|4.1 GB"
)
DEFAULT_SELECTION=(qwen3)

MODELS_DIR="${LOCALAI_MODELS:-$HOME/.localai/models}"
if [[ "$(uname -s)" == "Darwin" ]]; then BACKEND="metal-audio-cpp"; else BACKEND="audio-cpp"; fi
FORCE=0
DRY_RUN=0
SELECTION=()

usage() { sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'; }
die() { echo "ERROR: $*" >&2; exit 1; }
run() { if (( DRY_RUN )); then echo "[dry-run] $*"; else "$@"; fi; }

while (( $# )); do
  case "$1" in
    --models-dir) MODELS_DIR="${2:?--models-dir needs a value}"; shift 2 ;;
    --backend)    BACKEND="${2:?--backend needs a value}"; shift 2 ;;
    --force)      FORCE=1; shift ;;
    --dry-run)    DRY_RUN=1; shift ;;
    -h|--help)    usage; exit 0 ;;
    -*)           die "Unknown option: $1 (use --help)" ;;
    *)            SELECTION+=("$1"); shift ;;
  esac
done
(( ${#SELECTION[@]} )) || SELECTION=("${DEFAULT_SELECTION[@]}")

[[ -d "$MODELS_DIR" ]] || die "Models folder not found: $MODELS_DIR (use --models-dir)"
command -v curl >/dev/null || die "curl is necessary"

lookup() {
  local key="$1" entry
  for entry in "${MODELS[@]}"; do
    [[ "${entry%%|*}" == "$key" ]] && { echo "$entry"; return 0; }
  done
  return 1
}

download() {
  local repo_path="$1" dest="$2"
  if command -v hf >/dev/null; then
    # hf puts the file at <local-dir>/<repo_path> and can resume.
    run hf download "$REPO" "$repo_path" --local-dir "$MODELS_DIR/audio-cpp"
  else
    run mkdir -p "$(dirname "$dest")"
    # -C - continues a download that stopped before.
    run curl -fL --retry 3 -C - -o "$dest" "$BASE_URL/$repo_path"
  fi
}

write_yaml() {
  local name="$1" model_path="$2" yaml="$MODELS_DIR/$1.yaml"
  if [[ -e "$yaml" && $FORCE -eq 0 ]]; then
    echo "  Config exists, not changed: $yaml (use --force to replace)"
    return
  fi
  if (( DRY_RUN )); then echo "[dry-run] write $yaml"; return; fi
  cat >"$yaml" <<EOF
backend: $BACKEND
known_usecases:
    - tts
name: $name
options:
    - backend:best
parameters:
    model: $model_path
EOF
  echo "  Config written: $yaml"
}

for key in "${SELECTION[@]}"; do
  entry="$(lookup "$key")" || die "Unknown model: $key (use --help)"
  IFS='|' read -r _ name repo_path size <<<"$entry"
  model_path="audio-cpp/$repo_path"
  dest="$MODELS_DIR/$model_path"

  echo "==> $name ($size)"
  download "$repo_path" "$dest"
  write_yaml "$name" "$model_path"
done

cat <<EOF

Done. Restart LocalAI if the new models do not show in the model list.
Test each model (replace <model>). Put the description in params.instruct, not in
"instructions": the audio-cpp backend of LocalAI sends "instructions" to some models
(Maya1, FireRedTTS3) with an option name that audio.cpp does not know.
For FireRedTTS3, also add "template_name":"voice_design","language":"English" to params.

  curl -s http://localhost:8080/v1/audio/speech \\
    -H "Authorization: Bearer \$TOKEN" -H "Content-Type: application/json" \\
    -d '{"model":"<model>","input":"Hello there.","params":{"instruct":"Dark villain character, male voice in his 60s, low pitch, smooth timbre, slow pacing."}}' \\
    -o test.wav
EOF
