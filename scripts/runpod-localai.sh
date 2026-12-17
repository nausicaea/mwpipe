#!/bin/sh
# Make a LocalAI pod on RunPod for the voices step, and make the key of mwpipe for it.
#
# Usage: scripts/runpod-localai.sh [OPTIONS] GPU
#        scripts/runpod-localai.sh [OPTIONS] --pod POD_ID
#
# GPU is the RunPod GPU type, for example "NVIDIA RTX A4000" (the ids of GET /v2/catalog/gpus). The script:
#
# 1. makes a pod from the template (or, with --wait, waits until a GPU is free), or uses the pod of --pod;
# 2. waits until LocalAI accepts connections (the guard made the admin account, see docs/voices-guide.md);
# 3. signs in as the admin, removes the account `mwpipe` of an earlier run (with its API keys), makes an invite
#    and the account `mwpipe` (role user), and makes an API key for it;
# 4. checks that the key gives the models, writes the key to secrets/tts_api_key (line NAME=key) and, if
#    config/voices.toml has one endpoint on proxy.runpod.net, the endpoint of the new pod.
#
# Options:
#   --template ID        the pod template (or RUNPOD_TEMPLATE_ID). Needed for a new pod.
#   --cloud CLOUD        COMMUNITY (default) or SECURE.
#   --volume GB          the size of the pod volume at /data (default 20). Not with --network-volume.
#   --network-volume ID  use this network volume at /data (Secure Cloud): the pod goes to its data center.
#   --wait               if no GPU is free: on Secure Cloud, wait in the queue of RunPod; on Community Cloud, try
#                        again each 5 minutes.
#   --stop-after HOURS   stop the pod automatically after this time. Not with --wait on Secure Cloud.
#   --name NAME          the name of the server in the key file and in voices.toml (default runpod).
#   --pod ID             make no pod: set up LocalAI on this pod (for example a pod from the queue).
#
# The RunPod API key comes from RUNPOD_API_KEY or secrets/runpod_api_key. The admin account comes from
# LOCALAI_ADMIN_EMAIL and LOCALAI_ADMIN_PASSWORD, or the script asks for it: use the values of the RunPod secrets
# localai_admin_email and localai_admin_password. The script writes no key or password to the terminal.
#
# Needs curl and jq.
set -eu

API=${RUNPOD_API_URL:-https://api.runpod.io}
INTERVAL=${RUNPOD_LOCALAI_INTERVAL:-20}      # seconds between two checks
RETRY=${RUNPOD_LOCALAI_RETRY:-300}           # seconds between two tries for a Community GPU
TIMEOUT=${RUNPOD_LOCALAI_TIMEOUT:-3600}      # seconds until LocalAI must accept connections
ROOT=$(cd "$(dirname "$0")/.." && pwd)
KEY_FILE=${TTS_KEY_FILE:-$ROOT/secrets/tts_api_key}
CONFIG=${VOICES_CONFIG:-$ROOT/config/voices.toml}
USER_EMAIL=mwpipe@mwpipe.invalid

usage() {
    sed -n '3,4p' "$0" | sed 's/^# //' >&2
    echo "See the start of $0 for the options." >&2
    exit 2
}

die() {
    echo "runpod-localai: $*" >&2
    exit 1
}

log() {
    echo "runpod-localai: $*" >&2
}

gpu="" template=${RUNPOD_TEMPLATE_ID:-} cloud=COMMUNITY volume=20 network="" wait=false stop_after="" name=runpod
pod=""
while [ $# -gt 0 ]; do
    case $1 in
        --template) [ $# -ge 2 ] || usage; template=$2; shift 2 ;;
        --cloud) [ $# -ge 2 ] || usage; cloud=$2; shift 2 ;;
        --volume) [ $# -ge 2 ] || usage; volume=$2; shift 2 ;;
        --network-volume) [ $# -ge 2 ] || usage; network=$2; shift 2 ;;
        --wait) wait=true; shift ;;
        --stop-after) [ $# -ge 2 ] || usage; stop_after=$2; shift 2 ;;
        --name) [ $# -ge 2 ] || usage; name=$2; shift 2 ;;
        --pod) [ $# -ge 2 ] || usage; pod=$2; shift 2 ;;
        -h | --help) usage ;;
        -*) echo "runpod-localai: unknown option $1" >&2; usage ;;
        *) [ -z "$gpu" ] || usage; gpu=$1; shift ;;
    esac
done

# check the arguments before the script makes anything
case $cloud in COMMUNITY | SECURE) ;; *) die "--cloud must be COMMUNITY or SECURE" ;; esac
case $volume in '' | *[!0-9]*) die "--volume must be a number of GB" ;; esac
[ "$volume" -ge 10 ] || die "--volume must be 10 GB or more"
case $stop_after in *[!0-9.]* | *.*.* | .) die "--stop-after must be a number of hours" ;; esac
case $name in '' | *[!A-Za-z0-9._-]*) die "--name may have only letters, digits, '.', '_' and '-'" ;; esac
case $pod in *[!a-z0-9]*) die "--pod must be the ID of a pod" ;; esac
if [ -n "$pod" ]; then
    [ -z "$gpu" ] || die "give a GPU or --pod, not both"
else
    [ -n "$gpu" ] || usage
    [ -n "$template" ] || die "a new pod needs --template (or RUNPOD_TEMPLATE_ID)"
    [ -z "$network" ] || [ "$cloud" = SECURE ] || die "a network volume needs --cloud SECURE"
    if $wait && [ "$cloud" = SECURE ] && [ -n "$stop_after" ]; then
        die "the queue of RunPod does not take --stop-after. Stop the pod yourself, or use --stop-after without --wait"
    fi
fi
command -v curl > /dev/null || die "needs curl"
command -v jq > /dev/null || die "needs jq"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
trap 'stty echo < /dev/tty 2> /dev/null; exit 130' INT TERM
chmod 700 "$tmp"

# the RunPod key goes to curl in a header file, not on the command line
runpod_key=${RUNPOD_API_KEY:-}
if [ -z "$runpod_key" ] && [ -r "$ROOT/secrets/runpod_api_key" ]; then
    runpod_key=$(tr -d ' \t\r\n' < "$ROOT/secrets/runpod_api_key")
fi
[ -n "$runpod_key" ] || die "no RunPod API key: set RUNPOD_API_KEY, or put the key in secrets/runpod_api_key"
(umask 077; printf 'Authorization: Bearer %s\n' "$runpod_key" > "$tmp/runpod-header")
unset runpod_key RUNPOD_API_KEY

ask() { # ask PROMPT SECRET: read a line from the terminal
    [ -r /dev/tty ] || die "$1: no terminal. Set the environment variables"
    printf '%s: ' "$1" > /dev/tty
    [ "$2" = no ] || stty -echo < /dev/tty
    IFS= read -r answer < /dev/tty || answer=""
    [ "$2" = no ] || { stty echo < /dev/tty; echo > /dev/tty; }
    printf '%s' "$answer"
}
admin_email=${LOCALAI_ADMIN_EMAIL:-}
admin_password=${LOCALAI_ADMIN_PASSWORD:-}
[ -n "$admin_email" ] || admin_email=$(ask "LocalAI admin email (secret localai_admin_email)" no)
[ -n "$admin_password" ] || admin_password=$(ask "LocalAI admin password (secret localai_admin_password)" yes)
[ -n "$admin_email" ] && [ -n "$admin_password" ] || die "the admin account needs an email and a password"
unset LOCALAI_ADMIN_EMAIL LOCALAI_ADMIN_PASSWORD

# call METHOD URL [CURL ARGS]: write the answer to $tmp/answer and the HTTP status (000: no answer) to stdout. A
# request body comes from stdin (--data-binary @-).
call() {
    method=$1 url=$2
    shift 2
    curl -sS -m 60 -o "$tmp/answer" -w '%{http_code}' -X "$method" "$@" "$url" 2> "$tmp/curl-error" || echo 000
}

runpod() { # runpod METHOD PATH [BODY]
    if [ $# -ge 3 ]; then
        printf '%s' "$3" | call "$1" "$API$2" -H @"$tmp/runpod-header" -H 'Content-Type: application/json' \
            --data-binary @-
    else
        call "$1" "$API$2" -H @"$tmp/runpod-header" < /dev/null
    fi
}

reason() { # the error text of the last answer
    jq -r '[.detail // .error // .message // .title, (.errors // [])[]] | map(select(type == "string")) | join("; ")' \
        "$tmp/answer" 2> /dev/null | head -n 1 | cut -c1-300
}

field() { # field JQ-FILTER: a value of the last answer
    jq -r "$1 // empty" "$tmp/answer" 2> /dev/null
}

# -- 1. the pod ------------------------------------------------------------------------------------------------

retry_later() { # retry_later CODE: true if no GPU is free (400 with that reason) or RunPod had a short failure
    case $1 in
        400) reason | grep -qiE 'no longer any instances|not available|no available|capacity|could not be placed' ;;
        000 | 429 | 5??) true ;;
        *) false ;;
    esac
}

wait_for_queue() { # wait_for_queue ID: wait until RunPod deploys the queued pod, and set $pod
    log "no GPU is free: the pod waits in the queue of RunPod (queued pod $1)"
    while :; do
        code=$(runpod GET "/v2/queued-pods/$1")
        [ "$code" = 200 ] || die "cannot read the queued pod $1 (HTTP $code): $(reason)"
        case $(field .status) in
            DEPLOYED) pod=$(field .podId); [ -n "$pod" ] && return ;;
            QUEUED) ;;
            *) die "the queued pod $1 is $(field .status): $(field .failureReason)" ;;
        esac
        sleep "$INTERVAL"
    done
}

make_pod() {
    mounts=$(jq -nc --argjson size "$volume" '{persistent: {size: $size, path: "/data"}}')
    centers='[]'
    if [ -n "$network" ]; then
        code=$(runpod GET "/v2/network-volumes/$network")
        [ "$code" = 200 ] || die "cannot read the network volume $network (HTTP $code): $(reason)"
        centers=$(jq -c '[.dataCenter]' "$tmp/answer")
        mounts=$(jq -nc --arg id "$network" '{network: [{volumeId: $id, path: "/data"}]}')
    fi
    stop_at=""
    if [ -n "$stop_after" ]; then
        stop_at=$(awk -v h="$stop_after" -v now="$(date -u +%s)" 'BEGIN { printf "%d", now + h * 3600 }')
        stop_at=$(date -u -d "@$stop_at" +%Y-%m-%dT%H:%M:%SZ 2> /dev/null || date -u -r "$stop_at" +%Y-%m-%dT%H:%M:%SZ)
    fi
    queue=false
    $wait && [ "$cloud" = SECURE ] && queue=true
    body=$(jq -nc --arg name "localai-$(date -u +%Y%m%d-%H%M)" --arg template "$template" --arg gpu "$gpu" \
        --arg cloud "$cloud" --argjson centers "$centers" --argjson mounts "$mounts" --arg stop "$stop_at" \
        --argjson queue "$queue" '
        {name: $name, templateId: $template, gpu: {id: $gpu, count: 1}, cloud: $cloud, dataCenterIds: $centers,
         mounts: $mounts}
        + (if $queue then {queue: {}} else {restarts: {policy: "ON_FAILURE", max: 2}} end)
        + (if $stop == "" then {} else {stopAt: $stop} end)')
    while :; do
        code=$(runpod POST /v2/pods "$body")
        case $code in
            201) pod=$(field .id); log "made the pod $pod ($gpu, $cloud, $(field .dataCenterId))"; return ;;
            202) wait_for_queue "$(field .id)"; log "RunPod made the pod $pod"; return ;;
        esac
        if $wait && [ "$cloud" = COMMUNITY ] && retry_later "$code"; then
            log "no $gpu is free on Community Cloud: next try in $RETRY seconds"
            sleep "$RETRY"
            continue
        fi
        die "RunPod did not make the pod (HTTP $code): $(reason)"
    done
}

if [ -z "$pod" ]; then
    make_pod
    [ -n "$pod" ] || die "RunPod gave no pod ID"
fi
base=${LOCALAI_URL:-https://$pod-8080.proxy.runpod.net}

# -- 2. wait for LocalAI ---------------------------------------------------------------------------------------

log "waiting for LocalAI on $base (the first start downloads the models: about 10 minutes)"
start=$(date +%s)
while :; do
    code=$(call GET "$base/api/auth/status" < /dev/null)
    if [ "$code" = 200 ]; then
        [ "$(field .authEnabled)" = true ] || die "LocalAI on $base has no user authentication: stop the pod"
        [ "$(field .hasUsers)" = true ] && break
    fi
    [ $(($(date +%s) - start)) -lt "$TIMEOUT" ] || die "LocalAI did not start in $TIMEOUT seconds: look at the log of the pod $pod"
    sleep "$INTERVAL"
done

# -- 3. the account mwpipe and its key ------------------------------------------------------------------------

admin_jar=$tmp/admin-cookies user_jar=$tmp/user-cookies
localai() { # localai METHOD PATH JAR [BODY]
    if [ $# -ge 4 ]; then
        printf '%s' "$4" | call "$1" "$base$2" -b "$3" -c "$3" -H 'Content-Type: application/json' --data-binary @-
    else
        call "$1" "$base$2" -b "$3" -c "$3" < /dev/null
    fi
}
: > "$admin_jar"
: > "$user_jar"

code=$(localai POST /api/auth/login "$admin_jar" \
    "$(jq -nc --arg e "$admin_email" --arg p "$admin_password" '{email: $e, password: $p}')")
unset admin_password
[ "$code" = 200 ] || die "the admin sign-in failed (HTTP $code): $(reason). Use the values of the RunPod secrets"
[ "$(field .user.role)" = admin ] || die "$admin_email is not an admin of LocalAI"

code=$(localai GET /api/auth/admin/users "$admin_jar")
[ "$code" = 200 ] || die "cannot read the users (HTTP $code): $(reason)"
old=$(jq -r --arg e "$USER_EMAIL" '.users[] | select(.email == $e) | .id' "$tmp/answer")
for id in $old; do
    code=$(localai DELETE "/api/auth/admin/users/$id" "$admin_jar")
    [ "$code" = 200 ] || die "cannot remove the old account $USER_EMAIL (HTTP $code): $(reason)"
    log "removed the old account $USER_EMAIL and its API keys"
done

code=$(localai POST /api/auth/admin/invites "$admin_jar" '{"expiresInHours":1}')
[ "$code" = 201 ] || die "cannot make an invite (HTTP $code): $(reason)"
invite=$(field .code)

user_password=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n') # 64 hex characters, used once
code=$(localai POST /api/auth/register "$user_jar" "$(jq -nc --arg e "$USER_EMAIL" --arg p "$user_password" \
    --arg i "$invite" '{email: $e, password: $p, name: "mwpipe", inviteCode: $i}')")
unset user_password invite
[ "$code" = 201 ] && [ "$(field .user.role)" = user ] || die "cannot make the account $USER_EMAIL (HTTP $code): $(reason)"

code=$(localai POST /api/auth/api-keys "$user_jar" "$(jq -nc --arg n "mwpipe $(date -u +%F)" '{name: $n}')")
[ "$code" = 201 ] || die "cannot make the API key (HTTP $code): $(reason)"
key=$(field .key)
[ -n "$key" ] || die "LocalAI gave no API key"

# -- 4. check the key, and write it -----------------------------------------------------------------------------

(umask 077; printf 'Authorization: Bearer %s\n' "$key" > "$tmp/key-header")
code=$(call GET "$base/v1/models" -H @"$tmp/key-header" < /dev/null)
[ "$code" = 200 ] || die "the new key does not give the models (HTTP $code): $(reason)"
models=$(jq -r '[.data[].id] | join(", ")' "$tmp/answer")

mkdir -p "$(dirname "$KEY_FILE")"
[ -f "$KEY_FILE" ] || (umask 077; : > "$KEY_FILE")
{
    grep -v "^[[:space:]]*$name[[:space:]]*=" "$KEY_FILE" || true
    printf '%s=%s\n' "$name" "$key"
} > "$tmp/keys"
cat "$tmp/keys" > "$KEY_FILE" # keep the mode of the file
chmod 600 "$KEY_FILE"
unset key
log "wrote the key of $name to $KEY_FILE"

endpoint="$base/v1"
pattern='^[[:space:]]*endpoint[[:space:]]*=[[:space:]]*"https://[a-z0-9]*-8080\.proxy\.runpod\.net/v1"'
if [ -f "$CONFIG" ] && [ "$(grep -c "$pattern" "$CONFIG")" = 1 ]; then
    sed "s|$pattern|endpoint = \"$endpoint\"|" "$CONFIG" > "$tmp/config"
    cat "$tmp/config" > "$CONFIG"
    log "wrote the endpoint $endpoint to $CONFIG"
else
    log "set the endpoint of the server $name in $CONFIG: endpoint = \"$endpoint\""
fi
grep -q "^[[:space:]]*name[[:space:]]*=[[:space:]]*\"$name\"" "$CONFIG" 2> /dev/null \
    || log "the server needs name = \"$name\" in voices.toml ([tts] or [[tts.servers]])"
log "LocalAI on the pod $pod is ready. Models: $models"
