FROM docker.io/library/rust:1.100.0-slim-trixie

# Build dependencies for the checksummed GNU cpio 2.15 reference,
# plus tools the official suite and starter harness need.
RUN apt-get update && apt-get install -y --no-install-recommends \
    python3 ca-certificates curl make bzip2 xz-utils gcc libc6-dev \
    && rm -rf /var/lib/apt/lists/*

RUN rustup component add clippy

ARG GNU_VERSION=2.15
ARG GNU_SHA256=937610b97c329a1ec9268553fb780037bcfff0dcffe9725ebc4fd9c1aa9075db
ARG GNU_TARBALL=cpio-2.15.tar.bz2
RUN curl -fsSL -o /tmp/gnu.tarball "https://ftpmirror.gnu.org/gnu/cpio/cpio-2.15.tar.bz2" \
    && echo "${GNU_SHA256}  /tmp/gnu.tarball" | sha256sum -c \
    && mkdir /tmp/gb && tar -xjf /tmp/gnu.tarball -C /tmp/gb \
    && cd /tmp/gb/cpio-2.15 && ./configure --prefix=/usr/local >/dev/null && make -j"$(nproc)" >/dev/null && make install >/dev/null \
    && /usr/local/bin/cpio --version | head -n 1 \
    && cd / && rm -rf /tmp/gb /tmp/gnu.tarball

WORKDIR /work
