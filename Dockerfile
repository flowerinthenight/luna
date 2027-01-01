FROM rust:1.90.0-bookworm AS builder
RUN apt-get update && apt-get install -y \
    build-essential \
    cmake \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY Cargo.toml .
COPY Cargo.lock .
COPY rustfmt.toml .
COPY luna luna/
ARG ENABLE_HEDGE=true
RUN if [ "$ENABLE_HEDGE" = "true" ]; then \
        cargo build --release --locked; \
    else \
        cargo build --release --locked -p luna --no-default-features; \
    fi

FROM debian:stable-slim
RUN apt-get update && apt-get install -y \
    ca-certificates \
    libssl3 \
    && rm -rf /var/lib/apt/lists/*

RUN useradd -m -u 1000 luna
RUN mkdir -p /data /opt/luna/extensions && chown -R luna:luna /data /opt/luna
COPY --from=builder /app/target/release/luna /usr/local/bin/luna
USER luna
RUN /usr/local/bin/luna \
        --api-host-port 127.0.0.1:17688 \
        --extensions httpfs,aws,parquet \
        --extension-directory /opt/luna/extensions & \
    pid=$!; \
    i=0; \
    while [ "$i" -lt 60 ]; do \
        if ! kill -0 "$pid" 2>/dev/null; then \
            wait "$pid"; \
            exit 1; \
        fi; \
        if grep -qE ':4518 [0-9A-F:]+ 0A ' /proc/net/tcp 2>/dev/null; then \
            break; \
        fi; \
        sleep 1; \
        i=$((i + 1)); \
    done; \
    kill -TERM "$pid" 2>/dev/null || true; \
    wait "$pid" 2>/dev/null || true; \
    test -n "$(find /opt/luna/extensions -name httpfs.duckdb_extension -print -quit)"; \
    test -n "$(find /opt/luna/extensions -name aws.duckdb_extension -print -quit)"; \
    test -n "$(find /opt/luna/extensions -name parquet.duckdb_extension -print -quit)"
WORKDIR /data
EXPOSE 7688
CMD ["luna", "--api-host-port", "0.0.0.0:7688"]