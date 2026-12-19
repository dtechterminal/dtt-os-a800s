# Build environment for the DTT OS Buildroot tree (os/README.md).
# Debian stable; Buildroot's mandatory host packages, plus pigz (zlib licence, build host
# only) for the slot's gzip (board/a800s/post-image.sh).
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        bc bzip2 ca-certificates cpio file g++ gcc git gzip make patch \
        perl pigz python3 rsync sed tar unzip wget xz-utils squashfs-tools \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 br
USER br
WORKDIR /build
