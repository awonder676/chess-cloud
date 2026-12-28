# syntax=docker/dockerfile:1.7

# ==============================================================================
# Stage 1: Build latest Stockfish (AVX2 + AVX512 binaries, NNUE baked in)
# ==============================================================================
FROM ubuntu:22.04 AS stockfish-builder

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

# Build AVX2 (universal modern x86_64) and AVX512 (fast EPYC/Xeon) variants
RUN make -j"$(nproc)" build ARCH=x86-64-avx2 \
    && cp stockfish /usr/local/bin/stockfish-avx2 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-avx512 \
    && cp stockfish /usr/local/bin/stockfish-avx512

# ==============================================================================
# Stage 2: Build latest Lc0 with native CUDA support
# ==============================================================================
FROM nvidia/cuda:12.4.1-devel-ubuntu22.04 AS lc0-builder

ENV DEBIAN_FRONTEND=noninteractive
ARG LC0_REF=master

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    git \
    libeigen3-dev \
    ninja-build \
    pkg-config \
    python3 \
    python3-pip \
    python3-setuptools \
    python3-wheel \
    zlib1g-dev \
    && pip3 install --no-cache-dir meson \
    && rm -rf /var/lib/apt/lists/*

RUN git clone --depth 1 --branch "${LC0_REF}" --recurse-submodules \
    https://github.com/LeelaChessZero/lc0.git /src/lc0

WORKDIR /src/lc0

RUN meson setup build/release \
        --buildtype=release \
        -Dopencl=false \
        -Dblas=false \
        -Dgtest=false \
    && ninja -C build/release lc0

# ==============================================================================
# Stage 3: Build Rust chess-cloud-bridge (bullseye glibc 2.31 -> compatible with ubuntu 22.04)
# ==============================================================================
FROM rust:1.85-bullseye AS rust-builder

WORKDIR /src/chess-cloud
COPY Cargo.toml ./
COPY crates ./crates

RUN cargo build --release -p chess-cloud-bridge

# ==============================================================================
# Stage 4: Download latest BT4 weights (pre-baked for ~30s Vast.ai boot)
# ==============================================================================
FROM ubuntu:22.04 AS weights

ARG LC0_WEIGHTS_URL="https://storage.lczero.org/files/networks-contrib/BT4-1024x15x32h-swa-6147500-policytune-332.pb.gz"

RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /weights \
    && curl -fL --retry 3 -o /weights/bt4.pb.gz "${LC0_WEIGHTS_URL}"

# ==============================================================================
# Stage 5: Minimal CUDA Runtime Image
# ==============================================================================
FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04

ENV DEBIAN_FRONTEND=noninteractive \
    BRIDGE_BIND=0.0.0.0:8787 \
    WEB_DIR=/opt/chess-cloud/web \
    LC0_BIN=/usr/local/bin/lc0 \
    LC0_WEIGHTS=/opt/chess-cloud/weights/bt4.pb.gz \
    LC0_BACKEND=cuda-auto \
    AUTO_SHUTDOWN_MINUTES=60 \
    WARNING_LEAD_MINUTES=5

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    libcublas-12-4 \
    libgomp1 \
    openssh-server \
    zlib1g \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /opt/chess-cloud/weights /var/run/sshd

COPY --from=stockfish-builder /usr/local/bin/stockfish-avx2 /usr/local/bin/stockfish-avx2
COPY --from=stockfish-builder /usr/local/bin/stockfish-avx512 /usr/local/bin/stockfish-avx512
COPY --from=lc0-builder /src/lc0/build/release/lc0 /usr/local/bin/lc0
COPY --from=rust-builder /src/chess-cloud/target/release/chess-cloud-bridge /usr/local/bin/chess-cloud-bridge
COPY --from=weights /weights/bt4.pb.gz /opt/chess-cloud/weights/bt4.pb.gz
COPY web /opt/chess-cloud/web
COPY docker/entrypoint.sh /opt/chess-cloud/entrypoint.sh

RUN chmod +x /opt/chess-cloud/entrypoint.sh \
    /usr/local/bin/stockfish-avx2 \
    /usr/local/bin/stockfish-avx512 \
    /usr/local/bin/lc0 \
    /usr/local/bin/chess-cloud-bridge

EXPOSE 8787 22

ENTRYPOINT ["/opt/chess-cloud/entrypoint.sh"]
