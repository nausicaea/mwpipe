#!/bin/sh
# Convenience wrapper: it runs mwpipe in Docker with your UID and GID. The host needs Docker only.
#   ./mwpipe.sh run https://www.nexusmods.com/games/morrowind/collections/8euesh
#   ./mwpipe.sh postprocess
#   ./mwpipe.sh build-collection - --name "My list" < modlist.txt
#   ./mwpipe.sh voices
#   ./mwpipe.sh voices preview --actor fargoth
#   ./mwpipe.sh voices export - > voices.zip        ./mwpipe.sh voices import - < voices.zip
#   ./mwpipe.sh --detach voices     (-d: run in the background; the container stays for its log)
set -eu
cd "$(dirname "$0")"

[ -f .env ] || { echo "First, create .env (cp .env.example .env)" >&2; exit 1; }

# The compose secrets must exist. An empty file means "ask for the key" (Nexus) or "no key" (TTS service).
for secret in "${NEXUS_API_KEY_SECRET:-./secrets/nexus_api_key}" "${TTS_API_KEY_SECRET:-./secrets/tts_api_key}"; do
    if [ ! -e "$secret" ]; then
        mkdir -p "$(dirname "$secret")"
        (umask 077 && : > "$secret")
    fi
done

# The folders for the reference clips of the voices step ([cloning] method = "directory"), for the designed
# voices ([cloning] designed_dir) and for `voices preview`. Create them here, so that they belong to you and not
# to root.
mkdir -p "${TTS_REFERENCE_DIR:-./references}" "${DESIGNED_VOICES_DIR:-./designed-voices}" \
    "${VOICE_PREVIEW_DIR:-./voice-preview}"

# The container user must be your host user. With rootful Docker, this is your UID and GID. With a
# rootless runtime (rootless Docker, Podman), container UID 0 is your host user, and all other UIDs
# are subordinate IDs (/etc/subuid). Thus your own UID would become a subuid on the host. Container
# root keeps no capabilities (cap_drop, no-new-privileges). Set PUID and PGID to override.
rootless() {
    docker info --format '{{json .SecurityOptions}}' 2>/dev/null | grep -q 'rootless' && return 0
    docker info --format '{{.Host.Security.Rootless}}' 2>/dev/null | grep -q 'true'   # Podman
}
if [ -z "${PUID:-}" ] || [ -z "${PGID:-}" ]; then
    if rootless; then PUID=0 PGID=0; else PUID="$(id -u)" PGID="$(id -g)"; fi
fi
export PUID PGID
# Detached: a long run (for example the voices step) continues when you close the shell. The container stays
# after the run, so that its log stays available. Use this option, not `docker compose run -d`: compose
# alone does not use your UID and GID.
if [ "${1:-}" = -d ] || [ "${1:-}" = --detach ]; then
    shift
    name="$(docker compose run -d -T mwpipe "$@")"
    echo "mwpipe runs in the background, in the container ${name}." >&2
    echo "Show the log: docker logs -f ${name}    Remove the container after the run: docker rm ${name}" >&2
    exit 0
fi
# No pseudo-terminal if stdin or stdout is a pipe or file (for example, `build-collection - < list.txt` or
# `voices export - > voices.zip`): a terminal would change the bytes of the output.
tty=""; [ -t 0 ] && [ -t 1 ] || tty="-T"
exec docker compose run --rm $tty mwpipe "$@"
