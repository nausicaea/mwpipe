#!/bin/sh
# alpine-sources ROOT [PACKAGE...]
# Get the source code of the Alpine packages that are installed in the file system ROOT (default: all packages).
# /sources/alpine/NAME-VERSION has the build recipe (APKBUILD and patches) at the commit of the package, and the
# upstream archives. abuild verifies their checksums. /licenses/alpine has the list of the packages with their
# licences (PACKAGES.txt), and the licence files of the upstream archives.
# The Dockerfile runs this script (ADR-0021).
set -eu
root="$1"
shift
wanted=" $* "
# The official mirror. The GitLab server of Alpine refuses some automated clients.
aports=https://github.com/alpinelinux/aports.git
db="$root/usr/lib/apk/db/installed"
[ -f "$db" ] || db="$root/lib/apk/db/installed"
[ -f "$db" ] || { echo "No apk database in $root" >&2; exit 1; }
# The archives come from Alpine first, then from the upstream project: an old upstream address can stop working.
. /etc/os-release
export DISTFILES_MIRROR="https://distfiles.alpinelinux.org/distfiles/v${VERSION_ID%.*}"
mkdir -p /sources/alpine /licenses/alpine /tmp/aports
if [ ! -d /tmp/aports/.git ]; then git init -q /tmp/aports; fi

# One line for each package: name, version, origin, commit, licence.
awk 'function out() { if (p) print p "\t" v "\t" o "\t" c "\t" l; p = v = o = c = l = "" }
     /^P:/ { p = substr($0, 3) } /^V:/ { v = substr($0, 3) } /^o:/ { o = substr($0, 3) }
     /^c:/ { c = substr($0, 3) } /^L:/ { l = substr($0, 3) } /^$/ { out() } END { out() }' "$db" > /tmp/packages
if [ "$wanted" != "  " ]; then
    awk -F'\t' -v wanted="$wanted" 'index(wanted, " " $1 " ")' /tmp/packages > /tmp/wanted
    [ "$(wc -l < /tmp/wanted)" -eq "$#" ] || { echo "$root does not have all of:$wanted" >&2; exit 1; }
    mv /tmp/wanted /tmp/packages
fi
[ -s /tmp/packages ] || { echo "No packages in $db" >&2; exit 1; }
awk -F'\t' '{ print $1 " " $2 ": " $5 " (source: " $3 "-" $2 ")" }' /tmp/packages >> /licenses/alpine/PACKAGES.txt

cut -f2-4 /tmp/packages | sort -u > /tmp/origins
while IFS="$(printf '\t')" read -r version origin commit; do
    out="/sources/alpine/$origin-$version"
    [ ! -d "$out" ] || continue
    echo "alpine-sources: $origin $version ($commit)"
    git -C /tmp/aports fetch -q --depth 1 --filter=blob:none "$aports" "$commit"
    recipe="$(git -C /tmp/aports ls-tree -d --name-only FETCH_HEAD "main/$origin" "community/$origin")"
    [ -n "$recipe" ] || { echo "aports has no recipe for $origin at $commit" >&2; exit 1; }
    rm -rf /tmp/recipe
    mkdir -p "$out" /tmp/recipe
    git -C /tmp/aports archive FETCH_HEAD "$recipe" | tar -x -C /tmp/recipe
    cp -R "/tmp/recipe/$recipe/." "$out/"
    (cd "$out" && SRCDEST="$out" abuild -F fetch verify && SRCDEST="$out" abuild -F unpack) > /tmp/abuild.log 2>&1 ||
        { cat /tmp/abuild.log >&2; exit 1; }
    if [ -d "$out/src" ]; then
        (cd "$out/src" && find . -maxdepth 3 -type f \( -iname 'licen[cs]e*' -o -iname 'copying*' -o -iname 'copyright*' \
            -o -iname 'notice*' -o -iname artistic \) ! -name '*.[ch]') | while read -r file; do
            mkdir -p "/licenses/alpine/$origin/$(dirname "$file")"
            cp "$out/src/$file" "/licenses/alpine/$origin/$file"
        done
        rm -rf "$out/src"
    fi
    [ -d "/licenses/alpine/$origin" ] ||
        echo "$origin $version has no licence file: see the licence in the list and ../common" >> /licenses/alpine/PACKAGES.txt
done < /tmp/origins
