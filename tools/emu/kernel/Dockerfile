# Build environment for the dtt-emu Linux kernel (tools/emu/README.md).
# Debian stable with its ARM hard-float cross compiler.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        bc bison ca-certificates cpio flex gcc gcc-arm-linux-gnueabihf \
        libc6-dev libelf-dev libssl-dev make patch perl python3 wget xz-utils kmod \
    && rm -rf /var/lib/apt/lists/*
RUN useradd -m -u 1000 kb
USER kb
WORKDIR /build
