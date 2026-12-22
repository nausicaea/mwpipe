#!/bin/sh
# rust-sources SOURCE_DIR PROGRAM LICENSE_DIR
# Put all crates of the Cargo workspace SOURCE_DIR into SOURCE_DIR/vendor, and make cargo use them. Then write the
# licences of the crates in PROGRAM (THIRD-PARTY.txt) and the licence of PROGRAM to LICENSE_DIR.
# The Dockerfile runs this script for mwpipe, delta_plugin and plox (ADR-0021).
set -eu
source_dir="$1"
program="$2"
license_dir="$3"
here="$(cd "$(dirname "$0")" && pwd)"
cd "$source_dir"
mkdir -p .cargo "$license_dir"
cargo vendor --locked --quiet vendor > /tmp/vendor.toml
cat /tmp/vendor.toml >> .cargo/config.toml
# --offline: the metadata must come from the vendor folder, thus the source image has each crate of the list.
cargo metadata --locked --offline --format-version 1 \
    --filter-platform "$(rustc -vV | sed -n 's/^host: //p')" > /tmp/metadata.json
python3 "$here/third-party.py" "$program" < /tmp/metadata.json > "$license_dir/THIRD-PARTY.txt"
if [ -f LICENSE ]; then cp LICENSE "$license_dir/"; fi
