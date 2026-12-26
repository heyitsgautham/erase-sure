# Built by run.sh in this folder, from the repository root.
ARG BASE=ubuntu:24.04
FROM rust:1.100-bookworm AS build
WORKDIR /src/core
COPY core/Cargo.toml core/Cargo.lock ./
COPY core/src src
RUN cargo build --release --locked --bin securewipe

FROM ${BASE}
RUN apt-get update \
    && apt-get install -y --no-install-recommends nvme-cli hdparm gcc libc6-dev util-linux \
    && rm -rf /var/lib/apt/lists/*
COPY tests/emulated-drive /emu
RUN gcc -Wall -Werror -shared -fPIC -o /emu/drive.so /emu/drive.c -ldl \
    && for tool in nvme hdparm; do \
        real=$(command -v $tool); \
        printf '#!/bin/sh\nLD_PRELOAD=/emu/drive.so exec %s "$@"\n' "$real" >/emu/$tool; \
    done \
    && chmod +x /emu/nvme /emu/hdparm /emu/lsblk /emu/run.sh
COPY --from=build /src/core/target/release/securewipe /usr/local/bin/securewipe
CMD ["/emu/run.sh", "--inside"]
