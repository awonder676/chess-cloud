#!/usr/bin/env bash
set -euo pipefail

# Select fastest compatible Stockfish binary for this host CPU
if [[ -z "${STOCKFISH_BIN:-}" ]]; then
    if grep -q "avx512_vnni" /proc/cpuinfo && grep -q "avx512bw" /proc/cpuinfo; then
        export STOCKFISH_BIN="/usr/local/bin/stockfish-vnni512"
    elif grep -q "avx512f" /proc/cpuinfo && grep -q "avx512bw" /proc/cpuinfo; then
        export STOCKFISH_BIN="/usr/local/bin/stockfish-avx512"
    else
        export STOCKFISH_BIN="/usr/local/bin/stockfish-avx2"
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
echo "[chess-cloud] Timer:     auto-shutdown=${AUTO_SHUTDOWN_MINUTES:-60}m, warning=${WARNING_LEAD_MINUTES:-5}m"

exec /usr/local/bin/chess-cloud-bridge
