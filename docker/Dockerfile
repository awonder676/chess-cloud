# syntax=docker/dockerfile:1.7

# ==============================================================================
# Stage 1: Build latest Stockfish (AVX2 + AVX512 binaries, NNUE baked in)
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

# Build AVX2 (universal modern x86_64) and AVX512 (fast EPYC/Xeon) variants
RUN make -j"$(nproc)" build ARCH=x86-64-avx2 \
    && cp stockfish /usr/local/bin/stockfish-avx2 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-avx512 \
    && cp stockfish /usr/local/bin/stockfish-avx512

# ==============================================================================
# Stage 2: Build latest Lc0 with portable CUDA 12.8 support (3090/4090/5090/Ada)
# ==============================================================================
FROM nvidia/cuda:12.8.0-devel-ubuntu24.04 AS lc0-builder

ENV DEBIAN_FRONTEND=noninteractive
ARG LC0_REF=master

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    git \
    libeigen3-dev \
    meson \
    ninja-build \
    pkg-config \
    python3 \
    zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*

RUN git clone --depth 1 --branch "${LC0_REF}" --recurse-submodules \
    https://github.com/LeelaChessZero/lc0.git /src/lc0

WORKDIR /src/lc0

RUN meson setup build/release \
        --buildtype=release \
        -Dnative_arch=false \
        -Dnative_cuda=false \
        -Dopencl=false \
        -Dblas=false \
        -Dispc=false \
        -Donnx=false \
        -Dgtest=false \
    && ninja -C build/release lc0

# ==============================================================================
# Stage 3: Build Rust chess-cloud-bridge (bookworm glibc 2.36 -> compatible with ubuntu 24.04 glibc 2.39)
# ==============================================================================
FROM rust:latest AS rust-builder

WORKDIR /src/chess-cloud
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p chess-cloud-bridge

# ==============================================================================
# Stage 4: Download latest BT4 weights (pre-baked for ~30s Vast.ai boot)
# ==============================================================================
FROM ubuntu:24.04 AS weights

ARG LC0_WEIGHTS_URL="https://storage.lczero.org/files/networks-contrib/BT4-1024x15x32h-swa-6147500-policytune-332.pb.gz"

RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /weights \
    && curl -fL --retry 3 -o /weights/bt4.pb.gz "${LC0_WEIGHTS_URL}"

# ==============================================================================
# Stage 5: Minimal CUDA 12.8 Runtime Image (supports RTX 3090 / 4090 / 5090 / Ada)
# ==============================================================================
FROM nvidia/cuda:12.8.0-runtime-ubuntu24.04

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
    libcublas-12-8 \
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
