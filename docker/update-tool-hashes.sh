#!/bin/sh
# update-tool-hashes BASE_REF [DOCKERFILE [MLOX_PIN_FILE]]
# Set the pinned SHA-256 values of GOCoverify, Lumenaire and 7-Zip in the Dockerfile again, and the date and
# the SHA-256 values of the mlox rules in data/mlox-rules.txt (ADR 0010) if its commit changed. The script changes only
# the tools whose *_VERSION is different from the version in BASE_REF (a git commit, for example the base
# of a pull request). For a version that did not change, the script keeps the pinned values: a CI artifact
# that changes under the same tag must stop the build, not get a new pin without notice.
# The workflow .github/workflows/renovate-hashes.yml runs this script on Renovate branches.
set -eu
base="$1"
dockerfile="${2:-Dockerfile}"
here="$(cd "$(dirname "$0")" && pwd)"
old="$(git show "$base:./$dockerfile")"
tmp="$(mktemp)"
trap 'rm -f "$tmp" "$tmp.new" "$tmp.dl"' EXIT

# The ARG lines of the official 7-Zip release VERSION (file names without the dot: 26.06 -> 7z2606).
seven_zip_sha256() {
    for arch in amd64 arm64; do
        asset="7z$(echo "$1" | tr -d .)-linux-$(echo "$arch" | sed 's/amd64/x64/').tar.xz"
        curl -fsSL -o "$tmp.dl" "https://github.com/ip7z/7zip/releases/download/$1/$asset" ||
            { echo "No 7-Zip release file $asset" >&2; exit 1; }
        echo "ARG SEVENZIP_SHA256_$(echo "$arch" | tr '[:lower:]' '[:upper:]')=$(sha256sum "$tmp.dl" | cut -d' ' -f1)"
    done
}

for tool in gocoverify lumenaire sevenzip; do
    var="$(echo "$tool" | tr '[:lower:]' '[:upper:]')"
    new_version="$(sed -n "s/^ARG ${var}_VERSION=//p" "$dockerfile")"
    old_version="$(printf '%s\n' "$old" | sed -n "s/^ARG ${var}_VERSION=//p")"
    [ -n "$new_version" ] || { echo "$dockerfile has no ARG ${var}_VERSION" >&2; exit 1; }
    if [ "$new_version" = "$old_version" ]; then
        echo "$tool: version $new_version did not change, the SHA-256 values stay"
        continue
    fi
    echo "$tool: $old_version -> $new_version"
    if [ "$tool" = sevenzip ]; then
        seven_zip_sha256 "$new_version" > "$tmp"
    else
        sh "$here/fetch-gitlab-tool.sh" --print-sha256 "$tool" "$new_version" > "$tmp"
    fi
    while read -r line; do
        key="${line%%=*}"   # "ARG NAME_SHA256_ARCH"
        grep -q "^$key=" "$dockerfile" || { echo "$dockerfile has no $key" >&2; exit 1; }
        sed "s|^$key=.*|$line|" "$dockerfile" > "$tmp.new"
        cat "$tmp.new" > "$dockerfile"   # keep the mode and the inode of the file
        echo "  $line"
    done < "$tmp"
done

# The mlox rules of plox: a new commit gets its date and the SHA-256 values of its files. The values come
# from git, not from curl. MLOX_RULES_GIT can name another repository (for the tests).
mlox="${3:-data/mlox-rules.txt}"
if [ -f "$mlox" ]; then
    new_commit="$(sed -n 's/^MLOX_RULES_COMMIT=//p' "$mlox")"
    old_commit="$(git show "$base:./$mlox" 2>/dev/null | sed -n 's/^MLOX_RULES_COMMIT=//p')"
    if [ "$new_commit" = "$old_commit" ]; then
        echo "mlox-rules: commit $new_commit did not change, the date and the SHA-256 values stay"
    else
        echo "mlox-rules: ${old_commit:-none} -> $new_commit"
        src="$(mktemp -d)"
        git -C "$src" init -q
        git -C "$src" fetch -q --depth 1 "${MLOX_RULES_GIT:-https://github.com/DanaePlays/mlox-rules.git}" "$new_commit"
        set_value() {
            grep -q "^$1=" "$mlox" || { echo "$mlox has no $1" >&2; exit 1; }
            sed "s|^$1=.*|$1=$2|" "$mlox" > "$tmp.new"
            cat "$tmp.new" > "$mlox"
            echo "  $1=$2"
        }
        set_value MLOX_RULES_DATE "$(git -C "$src" log -1 --format=%cs FETCH_HEAD)"
        for file in base user; do
            git -C "$src" show "FETCH_HEAD:mlox_$file.txt" > "$tmp.dl"
            set_value "MLOX_$(echo "$file" | tr '[:lower:]' '[:upper:]')_SHA256" "$(sha256sum "$tmp.dl" | cut -d' ' -f1)"
        done
        rm -rf "$src"
    fi
fi
