# syntax=docker/dockerfile:1.7

# ==============================================================================
# Stage 1: Build Stockfish (AVX2 + AVX512 + VNNI512) with 1 SHARED NNUE (~65 MB)
# ==============================================================================
FROM debian:bookworm-slim AS stockfish-builder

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

# Download the official NNUE nets once, then build 3 tiny (~1.2 MB) SIMD binaries
# sharing the same external nn-*.nnue files (-DNNUE_EMBEDDING_OFF saves ~140 MB!).
RUN make net \
    && mkdir -p /out/bin \
    && cp nn-*.nnue /out/bin/ \
    && make -j"$(nproc)" build ARCH=x86-64-avx2 CXXFLAGS+="-DNNUE_EMBEDDING_OFF" \
    && strip stockfish && cp stockfish /out/bin/stockfish-avx2 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-avx512 CXXFLAGS+="-DNNUE_EMBEDDING_OFF" \
    && strip stockfish && cp stockfish /out/bin/stockfish-avx512 \
    && make clean \
    && make -j"$(nproc)" build ARCH=x86-64-vnni512 CXXFLAGS+="-DNNUE_EMBEDDING_OFF" \
    && strip stockfish && cp stockfish /out/bin/stockfish-vnni512

# ==============================================================================
# Stage 2: Build Ultra-Lean CPU Lc0 (OpenBLAS + Eigen, ~3 MB, ZERO CUDA bloat)
#          + Compact Nets (T1-256x10 Distilled Contempt + Maia-1900)
# ==============================================================================
FROM debian:bookworm-slim AS lc0-builder

ENV DEBIAN_FRONTEND=noninteractive
ARG LC0_REF=master
ARG LC0_WEIGHTS_URL="https://storage.lczero.org/files/networks-contrib/t1-256x10-distilled-swa-2432500.pb.gz"
ARG MAIA_WEIGHTS_URL="https://github.com/CSSLab/maia-chess/releases/download/v1.0/maia-1900.pb.gz"

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    curl \
    git \
    libeigen3-dev \
    libopenblas-dev \
    meson \
    ninja-build \
    pkg-config \
    python3 \
    zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*

RUN git clone --depth 1 --recurse-submodules --branch "${LC0_REF}" \
    https://github.com/LeelaChessZero/lc0.git /src/lc0

WORKDIR /src/lc0

RUN meson setup build --buildtype=release -Dgtest=false -Dblas=true -Deigen=true \
    && ninja -C build lc0 \
    && strip build/lc0 \
    && mkdir -p /out/weights \
    && curl -fsSL "${LC0_WEIGHTS_URL}" -o /out/weights/t1-256x10-contempt.pb.gz \
    && curl -fsSL "${MAIA_WEIGHTS_URL}" -o /out/weights/maia-1900.pb.gz

# ==============================================================================
# Stage 3: Build Rust chess-cloud-bridge (stripped)
# ==============================================================================
FROM rust:bookworm AS rust-builder

WORKDIR /src/chess-cloud
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release -p chess-cloud-bridge \
    && strip /src/chess-cloud/target/release/chess-cloud-bridge

# ==============================================================================
# Stage 4: Ultra-Lean Multi-Engine Runtime (~100-120 MB compressed, ~15-20s boot)
# ==============================================================================
FROM debian:bookworm-slim

ENV DEBIAN_FRONTEND=noninteractive \
    BRIDGE_BIND=0.0.0.0:8787 \
    WEB_DIR=/opt/chess-cloud/web \
    LC0_BIN=/usr/local/bin/lc0 \
    LC0_BACKEND=blas \
    LC0_WEIGHTS=/opt/chess-cloud/weights/t1-256x10-contempt.pb.gz \
    LC0_WEIGHTS_DIR=/opt/chess-cloud/weights \
    OPENBLAS_NUM_THREADS=1 \
    OMP_NUM_THREADS=1 \
    AUTO_SHUTDOWN_MINUTES=60 \
    WARNING_LEAD_MINUTES=5

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libgomp1 \
    libopenblas0-pthread \
    openssh-server \
    zlib1g \
    && rm -rf /var/lib/apt/lists/* /usr/share/doc/* /usr/share/man/* \
    && mkdir -p /var/run/sshd

COPY --from=stockfish-builder /out/bin/ /usr/local/bin/
COPY --from=lc0-builder /src/lc0/build/lc0 /usr/local/bin/lc0
COPY --from=lc0-builder /out/weights/ /opt/chess-cloud/weights/
COPY --from=rust-builder /src/chess-cloud/target/release/chess-cloud-bridge /usr/local/bin/chess-cloud-bridge
COPY web /opt/chess-cloud/web
COPY docker/entrypoint.sh /opt/chess-cloud/entrypoint.sh

RUN chmod +x /opt/chess-cloud/entrypoint.sh \
    /usr/local/bin/stockfish-avx2 \
    /usr/local/bin/stockfish-avx512 \
    /usr/local/bin/stockfish-vnni512 \
    /usr/local/bin/lc0 \
    /usr/local/bin/chess-cloud-bridge

EXPOSE 8787 22

ENTRYPOINT ["/opt/chess-cloud/entrypoint.sh"]
