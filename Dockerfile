FROM rust:1.90.0-bookworm AS planner
WORKDIR /planner
COPY Cargo.toml Cargo.lock ./
COPY luna/Cargo.toml luna/Cargo.toml
# Normalize only luna's package version so release version bumps do not
# invalidate the compiled dependency layer (including bundled libduckdb-sys).
RUN sed -i '/^\[workspace\.package\]/,/^\[/{s/^version = "[^"]*"/version = "0.0.0"/}' Cargo.toml \
    && awk 'BEGIN{in_luna=0} /^\[\[package\]\]/{in_luna=0} /^name = "luna"$/{in_luna=1} {if(in_luna && /^version = /){print "version = \"0.0.0\""; in_luna=0} else {print}}' Cargo.lock > Cargo.lock.tmp \
    && mv Cargo.lock.tmp Cargo.lock

FROM rust:1.90.0-bookworm AS builder
RUN apt-get update && apt-get install -y \
    build-essential \
    cmake \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=planner /planner/Cargo.toml /planner/Cargo.lock ./
COPY --from=planner /planner/luna/Cargo.toml luna/Cargo.toml
ARG ENABLE_HEDGE=true
RUN mkdir -p luna/src \
    && printf 'fn main() {}\n' > luna/src/main.rs \
    && if [ "$ENABLE_HEDGE" = "true" ]; then \
        cargo build --release --locked; \
    else \
        cargo build --release --locked -p luna --no-default-features; \
    fi \
    && rm -rf luna/src target/release/luna target/release/deps/luna-* target/release/.fingerprint/luna-*

COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY luna luna/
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