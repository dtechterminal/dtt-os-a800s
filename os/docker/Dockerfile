# Build environment for the DTT OS Buildroot tree (os/README.md).
# Debian stable; Buildroot's mandatory host packages, plus pigz (zlib licence, build host
# only) for the slot's gzip (board/a800s/post-image.sh).
# The base is pinned: what compiles the image that gets signed must not change with a tag. This is
# the digest of the multi-arch index (amd64 on CI, arm64 on a Mac), trixie-slim of 18 Dec 2026;
# bump it on purpose, with a release: `docker buildx imagetools inspect debian:trixie-slim`.
# The packages below still come from Debian's archive, signed by Debian, at today's versions.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
RUN apt-get update && apt-get install -y --no-install-recommends \
        bc bzip2 ca-certificates cpio file g++ gcc git gzip make patch \
        perl pigz python3 rsync sed tar unzip wget xz-utils squashfs-tools \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 br
USER br
WORKDIR /build
