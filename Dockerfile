FROM rust:1-slim-trixie AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src benches && echo 'fn main() {}' > src/main.rs && touch src/lib.rs && echo 'fn main() {}' > benches/hotpaths.rs \
 && cargo build --release --locked --bin fq-api \
 && rm -rf src benches target/release/fq-api target/release/deps/fq_api* target/release/.fingerprint/fq-api-*

COPY src ./src
COPY benches ./benches
RUN cargo build --release --locked --bin fq-api

FROM debian:trixie-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tzdata curl python3 \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /src/target/release/fq-api /app/fq-api
COPY deploy/adapter.py /app/adapter.py
COPY deploy/entrypoint.sh /app/entrypoint.sh
COPY font_maps /app/font_maps_bundled
COPY font_maps /app/font_maps
COPY legado-booksource-full.json /app/sources/legado-booksource-full.json

RUN chmod 755 /app/fq-api /app/adapter.py /app/entrypoint.sh \
 && mkdir -p /app/data/chapters/decoded_json /app/data/chapters/plaintext

ENV TZ=Asia/Shanghai \
    PORT=18092 \
    FQ_KEY_FILE=/app/data/crypt_keys.json \
    FQ_FONT_MAP_DIR=/app/font_maps \
    FQ_CHAPTER_CACHE=/app/data/chapters/decoded_json \
    FQ_PLAINTEXT_DIR=/app/data/chapters/plaintext \
    FQ_DEVICE_FILE=/app/data/device.json \
    FQ_ENABLE_ADB=false \
    FQ_ENABLE_ADAPTER=true \
    FQ_UPSTREAM=http://fqnovel-local:9999 \
    FQ_COMMENTS_UPSTREAM=http://127.0.0.1:18092 \
    FQ_LISTEN_HOST=0.0.0.0 \
    FQ_LISTEN_PORT=18091 \
    FQ_PUBLIC=http://127.0.0.1:18091 \
    FQ_SOURCE_DIR=/app/sources

EXPOSE 18091 18092

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s \
  CMD sh -c 'curl -fsS "http://127.0.0.1:${PORT}/health" >/dev/null && ([ "${FQ_ENABLE_ADAPTER}" != "true" ] || curl -fsS "http://127.0.0.1:${FQ_LISTEN_PORT}/health" >/dev/null)'

ENTRYPOINT ["/app/entrypoint.sh"]
