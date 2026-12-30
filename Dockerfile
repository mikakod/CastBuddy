# syntax=docker/dockerfile:1
#
# CastBuddy container - the same daemon as the native install, with
# MediaMTX, ffmpeg and mpv bundled. Multi-arch: linux/amd64 + linux/arm64
# (Apple Silicon via Docker Desktop).
#
#   docker build -t castbuddy:local .
#   docker run --rm -p 127.0.0.1:8080:8080 -p 49989:49989 \
#       -v ./data:/data -v ./media:/media:ro castbuddy:local
#
# deploy/docker-compose.yml wraps this with the hardened defaults.

### web dashboard ---------------------------------------------------------
FROM node:24-bookworm-slim AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

### rust daemon -----------------------------------------------------------
FROM rust:1-bookworm AS rust
WORKDIR /src
# The example config is compiled in: it becomes castbuddy.toml on first start.
COPY Cargo.toml Cargo.lock castbuddy.example.toml ./
COPY crates/ crates/
RUN cargo build --release --locked -p castbuddy

### runtime ---------------------------------------------------------------
FROM debian:trixie-slim
LABEL org.opencontainers.image.title="CastBuddy" \
      org.opencontainers.image.source="https://github.com/mikakod/CastBuddy" \
      org.opencontainers.image.licenses="MIT"
ARG TARGETARCH
ARG MEDIAMTX_VERSION=v1.21.2

# MediaMTX (managed child), ffmpeg (fan-out/player relay), mpv (headless
# encode player) - matching what the native install expects on PATH.
# The MediaMTX release asset is checksum-pinned (SHA-256 from the release's
# published checksums.sha256 file), so a swapped archive fails the build. Its
# MIT license text ships with the image at /usr/share/doc/mediamtx/LICENSE
# (ffmpeg/mpv carry theirs via the Debian packages).
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl ffmpeg mpv \
    && rm -rf /var/lib/apt/lists/* \
    && case "$TARGETARCH" in \
           amd64) MTX=amd64; SHA=121be6e00397e473a95d83c75f4fcd3819a6af3b0e1a50889cba43ab4fab6a27 ;; \
           arm64) MTX=arm64; SHA=180a235374a548d9133cdd5e20f5dbd8b01317be1c86e0d7e66df585dc42ed6f ;; \
           *) echo "unsupported arch: $TARGETARCH" >&2; exit 1 ;; \
       esac \
    && curl -fsSL -o /tmp/mediamtx.tar.gz \
        "https://github.com/bluenviron/mediamtx/releases/download/${MEDIAMTX_VERSION}/mediamtx_${MEDIAMTX_VERSION}_linux_${MTX}.tar.gz" \
    && echo "$SHA  /tmp/mediamtx.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/mediamtx.tar.gz -C /usr/local/bin mediamtx \
    && mkdir -p /usr/share/doc/mediamtx \
    && tar -xzf /tmp/mediamtx.tar.gz -C /usr/share/doc/mediamtx LICENSE \
    && rm /tmp/mediamtx.tar.gz

# Non-root user; /data holds config, logs and the generated MediaMTX
# config. WORKDIR is /data so the rolling log lands on the writable
# volume instead of the read-only image.
RUN useradd --uid 1000 --create-home castbuddy \
    && mkdir -p /data /media \
    && chown castbuddy:castbuddy /data

COPY --from=rust /src/target/release/castbuddy /usr/local/bin/castbuddy
COPY --from=web /src/web/dist /app/web/dist
COPY deploy/castbuddy.docker.toml /app/castbuddy.docker.toml
# --chmod: git tracks this file 0644, and GitHub's Linux builder preserves
# that through COPY - without the exec bit ENTRYPOINT fails with 126.
COPY --chmod=755 deploy/entrypoint.sh /app/entrypoint.sh

USER castbuddy
WORKDIR /data
# The share server; the dashboard is published on host-loopback only by
# the compose file. MediaMTX's ports stay loopback inside the container.
EXPOSE 49989 8080
ENTRYPOINT ["/app/entrypoint.sh"]
