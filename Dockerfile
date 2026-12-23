# syntax=docker/dockerfile:1
# Compiles on the build machine for either CPU type, so no slow emulation is needed.
FROM --platform=$BUILDPLATFORM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends python3-pip cmake \
 && pip3 install --break-system-packages --no-cache-dir "ziglang<0.16" cargo-zigbuild \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
ARG TARGETARCH
RUN case "$TARGETARCH" in \
      amd64) echo x86_64-unknown-linux-musl ;; \
      arm64) echo aarch64-unknown-linux-musl ;; \
      *) echo "unsupported CPU: $TARGETARCH" >&2; exit 1 ;; \
    esac > /target.txt && rustup target add "$(cat /target.txt)"
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY web ./web
# Each CPU type has its own caches because both are built at the same time.
RUN --mount=type=cache,target=/usr/local/cargo/registry,id=registry-$TARGETARCH \
    --mount=type=cache,target=/src/target,id=target-$TARGETARCH \
    cargo zigbuild --release --locked --target "$(cat /target.txt)" \
 && cp "target/$(cat /target.txt)/release/anime-theater" /anime-theater

FROM alpine:3.23
RUN apk add --no-cache ffmpeg su-exec tini tzdata ca-certificates
COPY --from=build /anime-theater /usr/local/bin/anime-theater
COPY --chmod=755 entrypoint.sh /entrypoint.sh
ENV PUID=1000 PGID=1000 TZ=Asia/Taipei
# Give freed memory back at once and avoid 2 MB pages. Measured with three downloads at full speed:
# the peak fell from 106 MB to 41 MB with no loss of speed.
ENV MIMALLOC_PURGE_DELAY=0 MIMALLOC_ALLOW_THP=0
EXPOSE 8080 42069
VOLUME ["/config", "/downloads"]
HEALTHCHECK --interval=60s --timeout=5s --start-period=20s CMD wget -qO /dev/null "http://127.0.0.1:${PORT:-8080}/healthz"
ENTRYPOINT ["/sbin/tini", "--", "/entrypoint.sh"]
