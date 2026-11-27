# syntax=docker/dockerfile:1
# Shared lyric-translation cache. Build from the REPOSITORY ROOT (cargo needs the workspace):
#
#   docker build -f crates/translation-cache/Dockerfile -t limusic-translation-cache .
#   docker run -d -p 8787:8787 -v limusic-tc:/data -e WRITE_TOKEN=… limusic-translation-cache
#
# Plain HTTP on $PORT; terminate TLS in front (cloudflared tunnel / reverse proxy, then set
# TRUST_PROXY=1 so per-IP rate limiting sees the real client). The build context is trimmed by
# Dockerfile.dockerignore next to this file.

FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p translation-cache \
 && cp target/release/limusic-translation-cache /usr/local/bin/

FROM debian:bookworm-slim
RUN useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin cache \
 && mkdir /data && chown cache:cache /data
COPY --from=build /usr/local/bin/limusic-translation-cache /usr/local/bin/
USER cache
ENV PORT=8787 \
    BIND=0.0.0.0 \
    DB_PATH=/data/translation-cache.sqlite \
    POST_PER_HOUR=60 \
    RUST_LOG=info
VOLUME /data
EXPOSE 8787
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/limusic-translation-cache"]
