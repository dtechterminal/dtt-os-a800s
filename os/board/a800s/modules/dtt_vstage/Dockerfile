# Build environment for our kernel modules (build.sh). Debian 11 because it is the last with a
# GCC 9 ARM cross compiler: the stock 4.9.84 kernel was built with GCC 9.1, and Linux 4.9 does
# not build with GCC 10 or later.
FROM debian:bullseye-slim
# Bullseye has left the regular mirrors; archive.debian.org keeps its final state.
RUN printf '%s\n' \
        'deb http://archive.debian.org/debian bullseye main' \
        'deb http://archive.debian.org/debian bullseye-updates main' \
        'deb http://archive.debian.org/debian-security bullseye-security main' \
        > /etc/apt/sources.list
RUN apt-get update && apt-get install -y --no-install-recommends \
        bc bison ca-certificates cpio flex gcc-9 gcc-9-arm-linux-gnueabihf \
        binutils-arm-linux-gnueabihf libc6-dev make patch perl python3 wget xz-utils \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 kb
USER kb
WORKDIR /build
