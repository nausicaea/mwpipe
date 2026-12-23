# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# mwpipe: Nexus collection -> OpenMW, plus plox, delta_plugin, GOCoverify, Lumenaire, tes3cmd and 7-Zip.
#
# The Dockerfile makes two images: the program image (the last stage) and the source image (`--target sources`), which
# has the source code of all programs in the program image. See ADR-0021 and THIRD-PARTY.md.
#
# Versions are only ever set in the annotated ARG lines below, which Renovate keeps current
# (see renovate.json5). Base images get their @sha256 digest from Renovate too.

# ---- Rust tools: built from source at a pinned tag -------------------------------------------
FROM rust:1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS rust-base
# g++ is needed by delta_plugin's directxtex crate (C++ build script); the others are for plox and git deps.
RUN apk add --no-cache g++ musl-dev openssl-dev openssl-libs-static git python3
# Remove the debug symbols from the tools (approximately 5 MiB less in the image).
ENV CARGO_PROFILE_RELEASE_STRIP=true
# A git tag can move, so the build uses the commit of the tag. Renovate updates the tag and the commit together.
# renovate: datasource=gitlab-tags depName=portmod/delta-plugin digest=commit
ARG DELTA_PLUGIN_VERSION=0.25.3
ARG DELTA_PLUGIN_COMMIT=757c0da9621c09a2eace7d25e6f101da2cc53efe
# renovate: datasource=github-tags depName=rfuzzo/plox digest=commit
ARG PLOX_VERSION=v0.5.0
ARG PLOX_COMMIT=f17ec41ccc59f9235db136282b5f76e916cd6e4a

FROM rust-base AS rust-tools
RUN cargo install --locked --git https://gitlab.com/portmod/delta-plugin --rev "$DELTA_PLUGIN_COMMIT" \
 && cargo install --locked --git https://github.com/rfuzzo/plox --rev "$PLOX_COMMIT" plox

# The source code of the same commits with all crates, and the licences of the crates.
FROM rust-base AS rust-tool-sources
COPY docker/third-party.py docker/rust-sources.sh /usr/local/lib/mwpipe/
RUN git config --global advice.detachedHead false \
 && fetch() { git init -q "/sources/$1" && git -C "/sources/$1" fetch -q --depth 1 "$2" "$3" \
      && git -C "/sources/$1" checkout -q FETCH_HEAD && rm -rf "/sources/$1/.git"; } \
 && fetch delta_plugin https://gitlab.com/portmod/delta-plugin "$DELTA_PLUGIN_COMMIT" \
 && fetch plox https://github.com/rfuzzo/plox "$PLOX_COMMIT" \
 && for tool in delta_plugin plox; do \
      sh /usr/local/lib/mwpipe/rust-sources.sh "/sources/$tool" "$tool" "/licenses/$tool" || exit 1; \
    done

# ---- Go tools: prebuilt binaries from the GitLab CI artifacts of a pinned tag ----------------
FROM alpine:3@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc AS go-tools
RUN apk add --no-cache curl git go unzip
ARG TARGETARCH
# The commit of the tag is for the source image. The build stops if the zip is from a different commit.
# renovate: datasource=gitlab-tags depName=modding-openmw/gocoverify digest=commit
ARG GOCOVERIFY_VERSION=1.1
ARG GOCOVERIFY_COMMIT=16bfb4d727aa32a0f2021c66bc5e034cf813f58e
# renovate: datasource=gitlab-tags depName=modding-openmw/lumenaire versioning=regex:^(?<major>\d+)\.(?<minor>\d+)(?:-(?<prerelease>test))?$ digest=commit
ARG LUMENAIRE_VERSION=1.0-test
ARG LUMENAIRE_COMMIT=b8f490016195472d8735086c88e123f0a6fceca3
# SHA-256 of each zip, for each architecture. Renovate cannot calculate these. When it changes a version
# above, .github/workflows/renovate-hashes.yml sets the new values (docker/update-tool-hashes.sh).
# By hand: docker/fetch-gitlab-tool.sh --print-sha256 NAME VERSION
ARG GOCOVERIFY_SHA256_AMD64=5878ac3116d369b248cc46c0f7a8467e6d28db61088829d7f019bedc4def9abf
ARG GOCOVERIFY_SHA256_ARM64=9237c7925b6e43eadbf8d441b9b2b93a8178e5ba5db71e0ea8f30912ddbcd21f
ARG LUMENAIRE_SHA256_AMD64=6ff39fe0cd58af6894dd645a80cb55b72f2587c42108932fcb8b39b66462df0c
ARG LUMENAIRE_SHA256_ARM64=b40fe81f3b46eac11156c9653e0f804ac523596e03692672443a0ceebcaad2b8
COPY --chmod=0755 docker/fetch-gitlab-tool.sh /usr/local/bin/fetch-gitlab-tool
RUN case "$TARGETARCH" in \
      amd64) gocoverify_sha="$GOCOVERIFY_SHA256_AMD64" lumenaire_sha="$LUMENAIRE_SHA256_AMD64" ;; \
      arm64) gocoverify_sha="$GOCOVERIFY_SHA256_ARM64" lumenaire_sha="$LUMENAIRE_SHA256_ARM64" ;; \
      *) echo "No pinned SHA-256 for TARGETARCH=$TARGETARCH" >&2; exit 1 ;; \
    esac \
 && fetch-gitlab-tool gocoverify "$GOCOVERIFY_VERSION" "$gocoverify_sha" \
 && fetch-gitlab-tool lumenaire "$LUMENAIRE_VERSION" "$lumenaire_sha"
RUN source_of() { \
      grep -qx "Commit: $2" "/out/licenses/$1/version.txt" || { echo "$1: the zip is not from commit $2" >&2; return 1; }; \
      git init -q "/sources/$1" \
        && git -C "/sources/$1" fetch -q --depth 1 "https://gitlab.com/modding-openmw/$1" "$2" \
        && git -C "/sources/$1" checkout -q FETCH_HEAD && rm -rf "/sources/$1/.git" \
        && (cd "/sources/$1" && GOTOOLCHAIN=local GOFLAGS=-mod=mod go mod vendor); \
    } \
 && source_of gocoverify "$GOCOVERIFY_COMMIT" \
 && source_of lumenaire "$LUMENAIRE_COMMIT"
# The binaries contain the runtime and the standard library of Go (BSD-3-Clause).
ADD --checksum=sha256:911f8f5782931320f5b8d1160a76365b83aea6447ee6c04fa6d5591467db9dad \
    https://raw.githubusercontent.com/golang/go/go1.27.3/LICENSE /out/licenses/go/LICENSE

# ---- 7-Zip: the official static build. The Alpine package cannot extract RAR archives. ----------
FROM alpine:3@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc AS seven-zip
RUN apk add --no-cache curl xz
ARG TARGETARCH
# renovate: datasource=github-releases depName=ip7z/7zip
ARG SEVENZIP_VERSION=26.06
# SHA-256 of 7z<version>-linux-<x64|arm64>.tar.xz. When Renovate changes the version above,
# .github/workflows/renovate-hashes.yml sets the new values (docker/update-tool-hashes.sh).
# SRC is 7z<version>-src.tar.xz, for the source image.
ARG SEVENZIP_SHA256_SRC=a4e374c8f864f51df48c2cfd0e1413ec3b2ea030deae852d6a655402ebb61ac4
ARG SEVENZIP_SHA256_AMD64=2b539cf067b2ad48e1baa5093dbaa8818b73542d1222a0ffde9dc5f2922ea62e
ARG SEVENZIP_SHA256_ARM64=edcc408aacce77da5223728f2eceb5e9f6dc713b8a9df934ad21e2a7f7560627
RUN case "$TARGETARCH" in \
      amd64) arch=x64 sha="$SEVENZIP_SHA256_AMD64" ;; \
      arm64) arch=arm64 sha="$SEVENZIP_SHA256_ARM64" ;; \
      *) echo "No pinned SHA-256 for TARGETARCH=$TARGETARCH" >&2; exit 1 ;; \
    esac \
 && file="7z$(echo "$SEVENZIP_VERSION" | tr -d .)-linux-$arch.tar.xz" \
 && curl -fsSL -o "/tmp/$file" "https://github.com/ip7z/7zip/releases/download/$SEVENZIP_VERSION/$file" \
 && echo "$sha  /tmp/$file" | sha256sum -c - \
 && mkdir -p /tmp/7zip /out \
 && xz -dc "/tmp/$file" | tar -x -C /tmp/7zip 7zzs License.txt \
 && install -m 0755 /tmp/7zip/7zzs /out/7zz \
 && install -D -m 0644 /tmp/7zip/License.txt /out/licenses/7zip/License.txt \
 && /out/7zz | head -n 2
RUN file="7z$(echo "$SEVENZIP_VERSION" | tr -d .)-src.tar.xz" \
 && mkdir -p /sources/7zip \
 && curl -fsSL -o "/sources/7zip/$file" "https://github.com/ip7z/7zip/releases/download/$SEVENZIP_VERSION/$file" \
 && echo "$SEVENZIP_SHA256_SRC  /sources/7zip/$file" | sha256sum -c - \
 && xz -dc "/sources/7zip/$file" | tar -x -C /tmp/7zip DOC/copying.txt DOC/unRarLicense.txt \
 && install -m 0644 /tmp/7zip/DOC/copying.txt /tmp/7zip/DOC/unRarLicense.txt /out/licenses/7zip/

# ---- tes3cmd: a single Perl script, pinned to a commit ---------------------------------------
FROM scratch AS tes3cmd
# renovate: datasource=git-refs depName=tes3cmd packageName=https://github.com/john-moonsugar/tes3cmd branch=master
ARG TES3CMD_COMMIT=f72e9ed9dd18e8545dd0dc2a4056c250cf505790
ADD https://github.com/john-moonsugar/tes3cmd.git#${TES3CMD_COMMIT} /

# ---- mwpipe itself: a static musl binary, built from this checkout with the locked dependencies -------
FROM rust:1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS mwpipe
# aws-lc-rs (TLS) and mp3lame-sys (LAME, the MP3 encoder of the voices step) compile C code. They need no CMake,
# Go or bindgen on x86_64 and aarch64 musl.
RUN apk add --no-cache gcc musl-dev
# LAME asks for the CPU features with __builtin_cpu_supports on x86_64. Its symbol __cpu_model is in libgcc, and
# the static musl link of Rust does not link libgcc without this flag.
ENV CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C link-arg=-lgcc"
WORKDIR /build
# The same Rust version as CI. Renovate updates rust-toolchain.toml; the base image gives only rustup and the C tools.
COPY rust-toolchain.toml ./
RUN rustup toolchain install
COPY Cargo.toml Cargo.lock README.md UNLICENSE ./
COPY data data
COPY src src
# Cache mounts keep the crate registry and the compiled dependencies between local builds, so a change
# in src/ compiles only mwpipe. They are not in the image, thus the binary is copied out of target/.
# The type=gha cache in CI does not keep cache mounts. One target/ for each platform.
ARG TARGETPLATFORM
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/build/target,id=mwpipe-target-$TARGETPLATFORM,sharing=locked \
    cargo build --release --locked \
 && install -D -m 0755 target/release/mwpipe /out/mwpipe

# ---- The source code and the licences of mwpipe --------------------------------------------------
FROM mwpipe AS mwpipe-sources
RUN apk add --no-cache python3
COPY docker/third-party.py docker/rust-sources.sh /usr/local/lib/mwpipe/
WORKDIR /sources/mwpipe
COPY Cargo.toml Cargo.lock rust-toolchain.toml README.md THIRD-PARTY.md UNLICENSE Dockerfile ./
COPY data data
COPY docker docker
COPY src src
RUN sh /usr/local/lib/mwpipe/rust-sources.sh /sources/mwpipe mwpipe /licenses/mwpipe \
 && cp UNLICENSE /licenses/mwpipe/ \
 && doc="$(rustc --print sysroot)/share/doc/rust" \
 && mkdir -p /licenses/common /licenses/rust \
 && cp "$doc"/licenses/*.txt /licenses/common/ \
 && cp "$doc/COPYRIGHT-library.html" /licenses/rust/

# ---- The Alpine packages of the program image ----------------------------------------------------
FROM alpine:3@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc AS runtime-base
# Alpine packages are not version-pinned: Alpine drops old versions from its mirrors, so pins
# break builds within weeks. The base image digest (Renovate) is what moves them forward.
RUN apk add --no-cache perl libarchive-tools

# ---- The source code and the licences of these packages ------------------------------------------
FROM alpine:3@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc AS alpine-sources
RUN apk add --no-cache abuild curl git
COPY docker/alpine-sources.sh /usr/local/bin/alpine-sources
# From rust-base: only the packages that the static binaries contain.
RUN --mount=type=bind,from=runtime-base,target=/runtime --mount=type=bind,from=rust-base,target=/rust-base \
    sh /usr/local/bin/alpine-sources /runtime \
 && sh /usr/local/bin/alpine-sources /rust-base musl-dev openssl-dev

# ---- The source image: `docker build --target sources .` -----------------------------------------
FROM scratch AS sources
COPY THIRD-PARTY.md /
COPY --from=mwpipe-sources /sources /
COPY --from=rust-tool-sources /sources /
COPY --from=go-tools /sources /
COPY --from=seven-zip /sources /
COPY --from=alpine-sources /sources /
LABEL org.opencontainers.image.title="mwpipe sources" \
      org.opencontainers.image.description="The source code of all programs in the mwpipe image with the same tag." \
      org.opencontainers.image.url="https://github.com/nausicaea/mwpipe" \
      org.opencontainers.image.source="https://github.com/nausicaea/mwpipe"
ARG OCI_VERSION=dev
ARG OCI_REVISION=""
ARG OCI_CREATED=""
LABEL org.opencontainers.image.version="$OCI_VERSION" \
      org.opencontainers.image.revision="$OCI_REVISION" \
      org.opencontainers.image.created="$OCI_CREATED"

# ---- Runtime -------------------------------------------------------------------------------------
FROM runtime-base
# OCI image labels (https://github.com/opencontainers/image-spec/blob/main/annotations.md).
# The labels that change with each build (version, revision, created) are at the end of this file.
LABEL org.opencontainers.image.title="mwpipe" \
      org.opencontainers.image.description="Install a Nexus Mods collection for OpenMW and run delta_plugin, GOCoverify and Lumenaire." \
      org.opencontainers.image.url="https://github.com/nausicaea/mwpipe" \
      org.opencontainers.image.source="https://github.com/nausicaea/mwpipe" \
      org.opencontainers.image.documentation="https://github.com/nausicaea/mwpipe#readme" \
      org.opencontainers.image.licenses="Unlicense AND LGPL-3.0-only AND LGPL-2.1-or-later AND GPL-3.0-or-later AND GPL-2.0-only AND MPL-2.0 AND Apache-2.0 AND MIT AND BSD-3-Clause AND ISC"

COPY --from=rust-tools /usr/local/cargo/bin/delta_plugin /usr/local/cargo/bin/plox /usr/local/bin/
COPY --from=go-tools /out/gocoverify /out/lumenaire /usr/local/bin/
COPY --from=tes3cmd --chmod=0755 /tes3cmd /usr/local/bin/tes3cmd
COPY --from=seven-zip /out/7zz /usr/local/bin/
COPY --from=mwpipe /out/mwpipe /usr/local/bin/

# The licences of all contents (ADR-0021). THIRD-PARTY.md tells what the image contains and where the source code is.
COPY THIRD-PARTY.md /usr/share/licenses/
COPY --from=mwpipe-sources /licenses /usr/share/licenses/
COPY --from=rust-tool-sources /licenses /usr/share/licenses/
COPY --from=go-tools /out/licenses /usr/share/licenses/
COPY --from=seven-zip /out/licenses /usr/share/licenses/
COPY --from=tes3cmd /LICENSE /usr/share/licenses/tes3cmd/LICENSE
COPY --from=alpine-sources /licenses /usr/share/licenses/

# mwpipe's own directories. compose.yaml mounts named volumes on /cache and /state (a new volume copies
# the mode of the image directory, so 1777 lets any UID from compose's `user:` write to it) and the
# files in ./config on /config, read-only.
RUN mkdir -m 1777 /cache /state && mkdir /config

# Unprivileged user; compose.yaml maps it to your host UID/GID.
RUN adduser -D -u 1000 modder
USER modder
ENV HOME=/tmp \
    MWPIPE_CACHE_DIR=/cache MWPIPE_STATE_DIR=/state MWPIPE_CONFIG_DIR=/config
ENTRYPOINT ["mwpipe"]
CMD ["--help"]

# Build-specific OCI labels. They are last, so that a new value does not invalidate the layer cache.
# .github/workflows/docker.yml sets them; a local build gets the defaults.
ARG OCI_VERSION=dev
ARG OCI_REVISION=""
ARG OCI_CREATED=""
LABEL org.opencontainers.image.version="$OCI_VERSION" \
      org.opencontainers.image.revision="$OCI_REVISION" \
      org.opencontainers.image.created="$OCI_CREATED"
