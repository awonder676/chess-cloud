#!/usr/bin/env bash
set -euo pipefail

# Prevent OpenBLAS/OpenMP inside Lc0 from spawning nproc threads per worker and choking Stockfish
export OPENBLAS_NUM_THREADS="${OPENBLAS_NUM_THREADS:-1}"
export OMP_NUM_THREADS="${OMP_NUM_THREADS:-1}"

# The image has no SSH host keys, so that no two boxes share one. A key that Talon sent stays.
if ! ls /etc/ssh/ssh_host_*_key >/dev/null 2>&1; then
    ssh-keygen -A >/dev/null || true
fi
# On Vast.ai the SSH server starts at the same moment, and ends at once if it finds no key.
if [[ -n "${CONTAINER_ID:-}" ]]; then
    ( sleep 3; pgrep -x sshd >/dev/null || { mkdir -p /run/sshd; /usr/sbin/sshd; } ) &
fi

# Select fastest compatible Stockfish binary for this host CPU (all 3 share /usr/local/bin/nn-*.nnue)
if [[ -z "${STOCKFISH_BIN:-}" ]]; then
    if grep -q "avx512_vnni" /proc/cpuinfo && grep -q "avx512bw" /proc/cpuinfo; then
        export STOCKFISH_BIN="/usr/local/bin/stockfish-vnni512"
    elif grep -q "avx512f" /proc/cpuinfo && grep -q "avx512bw" /proc/cpuinfo; then
        export STOCKFISH_BIN="/usr/local/bin/stockfish-avx512"
    else
        export STOCKFISH_BIN="/usr/local/bin/stockfish-avx2"
    fi
fi

# Auto-detect NVIDIA GPU for Lc0: use native cuda-auto (RTX A2000/3090/4090/5090),
# or cleanly fall back to CPU blas on GPU-less hosts.
if [[ -z "${LC0_BACKEND:-}" || "${LC0_BACKEND}" == "cuda-auto" ]]; then
    if [[ -e /dev/nvidia0 ]] || command -v nvidia-smi >/dev/null 2>&1; then
        export LC0_BACKEND="cuda-auto"
    else
        export LC0_BACKEND="blas"
    fi
fi

# Auto-size Stockfish Hash to ~25% of system RAM (capped at 16384 MB, min 512 MB) if not set
if [[ -z "${STOCKFISH_HASH_MB:-}" ]]; then
    total_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo 2>/dev/null || echo 8388608)
    hash_mb=$(( total_kb / 1024 / 4 ))
    if (( hash_mb < 512 )); then hash_mb=512; fi
    if (( hash_mb > 16384 )); then hash_mb=16384; fi
    export STOCKFISH_HASH_MB="${hash_mb}"
fi

echo "[chess-cloud] Stockfish: ${STOCKFISH_BIN} (Hash=${STOCKFISH_HASH_MB}MB)"
echo "[chess-cloud] Lc0:       ${LC0_BIN:-disabled} (Backend=${LC0_BACKEND:-cuda-auto}, Weights=${LC0_WEIGHTS:-none})"
echo "[chess-cloud] Timer:     auto-shutdown=${AUTO_SHUTDOWN_MINUTES:-60}m, warning=${WARNING_LEAD_MINUTES:-5}m"

exec /usr/local/bin/chess-cloud-bridge
