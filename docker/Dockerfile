# syntax=docker/dockerfile:1.7

# ==============================================================================
# Stage 1: Build latest Stockfish (AVX2 + AVX512 + VNNI512 binaries, NNUE baked in)
# ==============================================================================
FROM ubuntu:24.04 AS stockfish-builder

ENV DEBIAN_FRONTEND=noninteractive
ARG STOCKFISH_REF=master

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    curl \
    git \
    && rm -rf /var/lib/apt/lists/*

RUN git clone --depth 1 --branch "${STOCKFISH_REF}" \
    https://github.com/official-stockfish/Stockfish.git /src/stockfish

WORKDIR /src/stockfish/src

# Build AVX2 (universal), AVX512 (Xeon/EPYC), and VNNI512 (EPYC 9654/Zen4+/Sapphire Rapids)
RUN make -j"$(nproc)" build ARCH=x86-64-avx2 \
    && cp stockfish /usr/local/bin/stockfish-avx2 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-avx512 \
    && cp stockfish /usr/local/bin/stockfish-avx512 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-vnni512 \
    && cp stockfish /usr/local/bin/stockfish-vnni512

# ==============================================================================
# Stage 2: Build Rust chess-cloud-bridge
# ==============================================================================
FROM rust:latest AS rust-builder

WORKDIR /src/chess-cloud
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p chess-cloud-bridge

# ==============================================================================
# Stage 3: Ultra-Lean Stockfish Cloud Image (~200 MB, pulls in ~5s on Vast.ai)
# ==============================================================================
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive \
    BRIDGE_BIND=0.0.0.0:8787 \
    WEB_DIR=/opt/chess-cloud/web \
    LC0_BIN="" \
    LC0_WEIGHTS="" \
    AUTO_SHUTDOWN_MINUTES=60 \
    WARNING_LEAD_MINUTES=5

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    libgomp1 \
    openssh-server \
    zlib1g \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /var/run/sshd

COPY --from=stockfish-builder /usr/local/bin/stockfish-avx2 /usr/local/bin/stockfish-avx2
COPY --from=stockfish-builder /usr/local/bin/stockfish-avx512 /usr/local/bin/stockfish-avx512
COPY --from=stockfish-builder /usr/local/bin/stockfish-vnni512 /usr/local/bin/stockfish-vnni512
COPY --from=rust-builder /src/chess-cloud/target/release/chess-cloud-bridge /usr/local/bin/chess-cloud-bridge
COPY web /opt/chess-cloud/web
COPY docker/entrypoint.sh /opt/chess-cloud/entrypoint.sh

RUN chmod +x /opt/chess-cloud/entrypoint.sh \
    /usr/local/bin/stockfish-avx2 \
    /usr/local/bin/stockfish-avx512 \
    /usr/local/bin/stockfish-vnni512 \
    /usr/local/bin/chess-cloud-bridge

EXPOSE 8787 22

ENTRYPOINT ["/opt/chess-cloud/entrypoint.sh"]
