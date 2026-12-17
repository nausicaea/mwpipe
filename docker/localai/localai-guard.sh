#!/bin/sh
# Start LocalAI for other computers only after the admin account exists (docs/voices-guide.md, ADR-0015).
#
# LocalAI makes the first account that registers the admin, also in the registration mode "invite". On a new
# database, a stranger could register first. This script prevents that:
#
# 1. It stops if BOOTSTRAP_ADMIN_EMAIL or BOOTSTRAP_ADMIN_PASSWORD is empty, is the text of a RunPod secret
#    that does not exist ("{{ RUNPOD_SECRET_... }}"), or is not valid.
# 2. It starts LocalAI on 127.0.0.1 only, with user authentication and the registration mode "invite".
# 3. If LocalAI has no users, it registers the admin account with the email and password.
# 4. It signs in with the email and password, and stops if the account is not an admin.
# 5. It stops LocalAI, and starts it again on LOCALAI_ADDRESS, without the two variables.
#
# The image runs this script before the entrypoint of LocalAI. The arguments go to LocalAI.
set -eu

# LOCALAI_GUARD_ENTRYPOINT and LOCALAI_GUARD_INTERVAL exist for the tests.
entrypoint=${LOCALAI_GUARD_ENTRYPOINT:-/entrypoint.sh}
timeout=${LOCALAI_GUARD_TIMEOUT:-1800}
interval=${LOCALAI_GUARD_INTERVAL:-2}

fail() {
    echo "localai-guard: $*" >&2
    exit 1
}

say() {
    echo "localai-guard: $*"
}

email=${BOOTSTRAP_ADMIN_EMAIL:-}
password=${BOOTSTRAP_ADMIN_PASSWORD:-}
unset BOOTSTRAP_ADMIN_EMAIL BOOTSTRAP_ADMIN_PASSWORD

case $email$password in
    *'{{'* | *'}}'*) fail "BOOTSTRAP_ADMIN_EMAIL or BOOTSTRAP_ADMIN_PASSWORD is the text of a RunPod secret. Make the secret in RunPod." ;;
esac
[ -n "$email" ] || fail "BOOTSTRAP_ADMIN_EMAIL is empty."
[ -n "$password" ] || fail "BOOTSTRAP_ADMIN_PASSWORD is empty."
# Only these characters, so that the values need no escape in JSON.
case $email in
    *[!A-Za-z0-9._%+@-]* | *@*@* | @* | *@) fail "BOOTSTRAP_ADMIN_EMAIL is not a valid email address." ;;
    *@*) ;;
    *) fail "BOOTSTRAP_ADMIN_EMAIL is not a valid email address." ;;
esac
case $password in
    *[!A-Za-z0-9+/=._~-]*) fail "BOOTSTRAP_ADMIN_PASSWORD has a character that is not permitted. Use the output of 'openssl rand -base64 32'." ;;
esac
[ "${#password}" -ge 20 ] || fail "BOOTSTRAP_ADMIN_PASSWORD has fewer than 20 characters."
# LocalAI refuses a password with more than 72 characters (the limit of bcrypt).
[ "${#password}" -le 72 ] || fail "BOOTSTRAP_ADMIN_PASSWORD has more than 72 characters. Use the output of 'openssl rand -base64 32'."

case ${LOCALAI_REGISTRATION_MODE:-invite} in
    invite) ;;
    *) fail "LOCALAI_REGISTRATION_MODE must be invite (or not set)." ;;
esac
case ${LOCALAI_DISABLE_LOCAL_AUTH:-false} in
    false) ;;
    *) fail "LOCALAI_DISABLE_LOCAL_AUTH must be false: the admin account signs in with a password." ;;
esac
# The image installs a pinned omnivoice-cpp-hq (models.yaml). The gallery entry of the same name would replace it
# with the files and the backend of the master branch of LocalAI.
case ",${LOCALAI_MODELS:-}," in
    *[,\ ]omnivoice-cpp-hq[,\ ]*) fail "LOCALAI_MODELS has omnivoice-cpp-hq: the image installs a pinned version of it. Remove it from LOCALAI_MODELS." ;;
esac
# A backend in LOCALAI_BACKENDS_PATH replaces the pinned backend of the image with the same alias.
for dir in ${LOCALAI_BACKENDS_PATH:+"$LOCALAI_BACKENDS_PATH"/*omnivoice-cpp*}; do
    if [ -d "$dir" ]; then
        say "warning: $dir replaces the pinned backend omnivoice-cpp of the image. Remove it to use the pinned version."
    fi
done
case $timeout$interval in
    *[!0-9]*) fail "LOCALAI_GUARD_TIMEOUT must be a number of seconds." ;;
esac
export LOCALAI_AUTH=true LOCALAI_REGISTRATION_MODE=invite

address=${LOCALAI_ADDRESS:-:8080}
port=${address##*:}
case $port in
    '' | *[!0-9]*) fail "LOCALAI_ADDRESS must end with a port, for example 0.0.0.0:8080." ;;
esac
local_url=http://127.0.0.1:$port
credentials="{\"email\":\"$email\",\"password\":\"$password\",\"name\":\"admin\"}"

# The error message and code in an answer of LocalAI, for example: (password_too_weak) password is too easy to guess.
# The answers of LocalAI do not contain the password.
reason() {
    code=$(printf '%s' "$1" | sed -n 's/.*"error_code":"\([^"]*\)".*/\1/p')
    message=$(printf '%s' "$1" | sed -n 's/.*"error":"\([^"]*\)".*/\1/p')
    printf '%s' "${code:+($code) }${message:-no error message}"
}

# The body goes through stdin: the arguments of a process are visible to all users of the container.
post() {
    printf '%s' "$credentials" | curl -sS --max-time 30 -H 'Content-Type: application/json' --data-binary @- "$local_url$1"
}

say "starting LocalAI on 127.0.0.1:$port to check the admin account"
LOCALAI_ADDRESS=127.0.0.1:$port "$entrypoint" "$@" &
pid=$!
trap 'kill "$pid" 2>/dev/null || :' EXIT

waited=0
until status=$(curl -sSf --max-time 5 "$local_url/api/auth/status" 2>/dev/null); do
    kill -0 "$pid" 2>/dev/null || fail "LocalAI stopped before it was ready."
    [ "$waited" -lt "$timeout" ] || fail "LocalAI was not ready after $timeout seconds (LOCALAI_GUARD_TIMEOUT)."
    sleep "$interval"
    waited=$((waited + interval))
done

case $status in
    *'"authEnabled":true'*) ;;
    *) fail "LocalAI did not turn on user authentication." ;;
esac
case $status in
    *'"hasUsers":false'*)
        say "LocalAI has no users: registering the admin account"
        answer=$(post /api/auth/register) || fail "LocalAI did not register the admin account."
        case $answer in
            *'"role":"admin"'*) ;;
            *'"role":"'*) fail "LocalAI did not make the new account an admin." ;;
            *) fail "LocalAI did not register the admin account: $(reason "$answer")" ;;
        esac
        ;;
esac
answer=$(post /api/auth/login) || fail "LocalAI did not accept the admin account."
case $answer in
    *'"role":"admin"'*) say "the admin account is correct" ;;
    *'"role":"'*) fail "the account of BOOTSTRAP_ADMIN_EMAIL is not an admin. Another person may have registered first: remove the database and start again." ;;
    *) fail "LocalAI did not accept the email and password of BOOTSTRAP_ADMIN_*: $(reason "$answer"). If another person registered first, remove the database and start again." ;;
esac

kill "$pid"
wait "$pid" || :
trap - EXIT
unset credentials password answer
say "starting LocalAI on $address"
exec "$entrypoint" "$@"
