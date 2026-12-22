#!/bin/sh
# update-tool-hashes BASE_REF [DOCKERFILE [MLOX_PIN_FILE [LOCALAI_MODELS_FILE]]]
# Set the pinned SHA-256 values of GOCoverify, Lumenaire and 7-Zip in the Dockerfile again, the date and
# the SHA-256 values of the mlox rules in data/mlox-rules.txt (ADR 0010) if its commit changed, and the commit
# and the SHA-256 values of the Hugging Face files in docker/localai/models.yaml if the commit of their
# repository changed. The script changes only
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
trap 'rm -f "$tmp" "$tmp.new" "$tmp.dl" "$tmp.files" "$tmp.files.yaml"' EXIT

# The ARG lines of the official 7-Zip release VERSION (file names without the dot: 26.06 -> 7z2606).
seven_zip_sha256() {
    for arch in amd64 arm64; do
        asset="7z$(echo "$1" | tr -d .)-linux-$(echo "$arch" | sed 's/amd64/x64/').tar.xz"
        curl -fsSL -o "$tmp.dl" "https://github.com/ip7z/7zip/releases/download/$1/$asset" ||
            { echo "No 7-Zip release file $asset" >&2; exit 1; }
        echo "ARG SEVENZIP_SHA256_$(echo "$arch" | tr '[:lower:]' '[:upper:]')=$(sha256sum "$tmp.dl" | cut -d' ' -f1)"
    done
    asset="7z$(echo "$1" | tr -d .)-src.tar.xz"
    curl -fsSL -o "$tmp.dl" "https://github.com/ip7z/7zip/releases/download/$1/$asset" ||
        { echo "No 7-Zip release file $asset" >&2; exit 1; }
    echo "ARG SEVENZIP_SHA256_SRC=$(sha256sum "$tmp.dl" | cut -d' ' -f1)"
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

# The model files of the LocalAI image. A Hugging Face repository has a git-refs pin for Renovate:
#   # renovate: datasource=git-refs depName=x packageName=https://huggingface.co/OWNER/REPO branch=main
#   # NAME=<commit>
# Each "uri: huggingface://OWNER/REPO/FILE@<commit>" gets the new commit, and the "sha256:" line of its entry
# gets the SHA-256 of FILE at that commit, from the Hugging Face API. HF_API can name another API (for the tests).
models="${4:-docker/localai/models.yaml}"
if [ -f "$models" ]; then
    sed -n 's|^ *# renovate: datasource=git-refs .*packageName=https://huggingface\.co/\([^ ]*\) .*|\1|p' "$models" |
    while read -r repo; do
        new_commit="$(sed -n "\|packageName=https://huggingface\.co/$repo |{n;s/^ *# [A-Z0-9_]*=\([0-9a-f]\{40\}\)$/\1/p;}" "$models")"
        old_commit="$(git show "$base:./$models" 2>/dev/null |
            sed -n "\|packageName=https://huggingface\.co/$repo |{n;s/^ *# [A-Z0-9_]*=\([0-9a-f]\{40\}\)$/\1/p;}")"
        [ -n "$new_commit" ] || { echo "$models has no commit line after the pin of $repo" >&2; exit 1; }
        if [ "$new_commit" = "$old_commit" ]; then
            echo "$repo: commit $new_commit did not change, the SHA-256 values stay"
            continue
        fi
        echo "$repo: ${old_commit:-none} -> $new_commit"
        curl -fsSL -o "$tmp.dl" "${HF_API:-https://huggingface.co/api}/models/$repo/revision/$new_commit?blobs=true" ||
            { echo "No Hugging Face API answer for $repo at $new_commit" >&2; exit 1; }
        jq -r '.siblings[] | select(.lfs.sha256) | "\(.rfilename) \(.lfs.sha256)"' "$tmp.dl" > "$tmp.files"
        awk -v repo="$repo" -v commit="$new_commit" -v files="$tmp.files" '
            BEGIN { while ((getline line < files) > 0) { split(line, f, " "); sha[f[1]] = f[2] } }
            { text[NR] = $0 }
            END {
                prefix = "huggingface://" repo "/"
                for (i = 1; i <= NR; i++) {
                    at = index(text[i], prefix)
                    if (text[i] !~ /^ *(- )?uri: / || at == 0) continue
                    rest = substr(text[i], at + length(prefix))
                    file = rest; sub(/@[0-9a-f]+$/, "", file)
                    if (!(file in sha)) { print "No file " file " in " repo " at " commit > "/dev/stderr"; failed = 1; exit 1 }
                    text[i] = substr(text[i], 1, at - 1) prefix file "@" commit
                    for (j = i - 1; j >= i - 2 && j >= 1; j--) {
                        if (text[j] ~ /sha256: /) { sub(/sha256: .*/, "sha256: " sha[file], text[j]); done = 1; break }
                    }
                    if (!done) { print "No sha256 line before the uri of " file > "/dev/stderr"; failed = 1; exit 1 }
                    done = 0
                    print "  " file " " sha[file]
                }
                if (failed) exit 1
                for (i = 1; i <= NR; i++) print text[i] > (files ".yaml")
            }' "$models" >&2
        cat "$tmp.files.yaml" > "$models"
        rm -f "$tmp.files.yaml"
    done
fi
