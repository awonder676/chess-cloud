# chess-cloud

Personal cloud-powered chess analysis & database platform to replace ChessBase Engine Cloud using Vast.ai spot/on-demand GPUs (~5–12× cheaper).

## Roadmap

- **Phase 1 (Implemented):** Rust workspace + Vast.ai CLI + pre-baked CUDA Docker image (`ghcr.io/awonder676/chess-cloud-engine:latest`) running **Stockfish (CPU)** + **Lc0 BT4 (CUDA GPU)** simultaneously with switchable Contempt profiles and 60-minute auto-shutdown (+ 5-minute warning & extend).
- **Phase 2 (Implemented):** 4-quadrant responsive Web Analysis Board (`web/`, inspired by `awonder676/trapdoor` → `trapdoor_v1`) served directly by `chess-cloud-bridge` with dual Stockfish + Lc0 kibitzers, 1-click Contempt switching, eval graph, nested variations/annotations, PGN import/export/share, and phone-friendly tabbed view.
- **Phase 3 (Next):** Rust 12M-game PGN indexer (Zobrist hashing, sub-50ms tree/game lookups), instant category filters, and TWIC incremental updates.

---

## Architecture (Phase 1)

| Crate / Path | Purpose |
| --- | --- |
| `crates/chess-cloud-core` | Shared UCI parser, Lc0 Contempt profiles, HTTP/WS protocol types, Vast.ai models & ChessBase Ducats/min (`$/hr ÷ 6`) |
| `crates/chess-cloud-bridge` | Dual-engine HTTP + WebSocket server running inside the Vast.ai container (Stockfish + Lc0 + 60m watchdog) |
| `crates/chess-cloud-cli` | Local `chess-cloud` CLI for Vast.ai search/launch/destroy and direct SSH-tunneled engine control |
| `web/` | Zero-build 4-quadrant ChessBase Web Analysis Board (desktop + phone) served directly by `chess-cloud-bridge` at `/` |
| `docker/Dockerfile` | Multi-stage CUDA image with Stockfish (AVX2 + AVX512), Lc0 (CUDA), BT4-1024x15x32h weights, `chess-cloud-bridge`, and `web/` |
| `.github/workflows/` | Automated GHCR image build (`build-engine-image.yml`) + Rust CI & Windows/Linux CLI binaries (`ci.yml`) |

---

## Quickstart

### 1. Push to GitHub to Build the Public GHCR Image & CLI

Create the public repo `awonder676/chess-cloud` on GitHub and push:

```powershell
git remote add origin https://github.com/awonder676/chess-cloud.git
git push -u origin main
```

GitHub Actions will automatically:
1. Build and push `ghcr.io/awonder676/chess-cloud-engine:latest` (check **Packages** on GitHub and verify its visibility is **Public** so Vast.ai can pull it without a registry token).
2. Run `cargo test --workspace` and upload pre-built `chess-cloud-windows-x64.exe` and `chess-cloud-linux-x64` CLI binaries in the **Actions** artifacts.

*(To build locally on Windows, install Rust via `winget install Rustlang.Rustup` and run `cargo build --release -p chess-cloud-cli`.)*

---

### 2. Test Manually on Vast.ai via SSH (No Vast API Key Needed)

1. Rent any NVIDIA GPU machine on [cloud.vast.ai](https://cloud.vast.ai) using Docker image:
   ```
   ghcr.io/awonder676/chess-cloud-engine:latest
   ```
   with **SSH** launch mode and on-start command `/opt/chess-cloud/entrypoint.sh &`.
2. Open an SSH tunnel from your PC to the Vast.ai instance:
   ```powershell
   ssh -N -L 8787:127.0.0.1:8787 root@<vast-ssh-host> -p <vast-ssh-port>
   ```
3. **Open the 4-Quadrant Web Analysis Board** in your browser at:
   ```
   http://127.0.0.1:8787
   ```
   Both Stockfish (CPU) and Lc0 BT4 (CUDA GPU) connect automatically over WebSocket, with 1-click Contempt profile switching, Eval Graph, nested variations, PGN Share/Export, and the 5-minute auto-shutdown warning banner.
4. Or control both engines from your terminal via `chess-cloud`:
   ```powershell
   # Check Stockfish, Lc0, active Contempt profile, and auto-shutdown countdown
   chess-cloud bridge status

   # List built-in Lc0 Contempt profiles
   chess-cloud bridge profiles

   # Switch Lc0 to White Prep (ContemptMode=white_side_analysis, WDLCalibrationElo=2700, Contempt=100)
   chess-cloud bridge contempt white-prep

   # Stream live dual-engine analysis (Stockfish + Lc0 simultaneously)
   chess-cloud bridge analyze --moves "e2e4 c7c5 g1f3 d7d6 d2d4 c5d4 f3d4" --multipv 3

   # Extend the 60-minute auto-shutdown timer (+60m) or switch to manual-only mode
   chess-cloud bridge extend --minutes 60
   chess-cloud bridge timer --disable

   # Manually shut down when done
   chess-cloud bridge shutdown
   ```

---

### 3. Automated Vast.ai Workflow (When You Add `VAST_API_KEY`)

Copy `.env.example` to `.env` and add your `VAST_API_KEY`:

```powershell
# Search GPUs with $/hr and equivalent ChessBase Ducats/min ($/hr ÷ 6)
chess-cloud search --gpu RTX_4090 --min-cpus 16 --min-ram 32 --spot

# Spin up an offer (default 60m auto-shutdown, 5m warning)
chess-cloud up <OFFER_ID> --auto-shutdown 60

# Check running instances & copy the printed SSH tunnel command
chess-cloud status

# Destroy instance to stop billing
chess-cloud down <INSTANCE_ID>
```

---

## Built-in Lc0 Contempt Profiles

| Preset | `ContemptMode` | `WDLCalibrationElo` | `Contempt` | `WDLEvalObjectivity` | `DrawScore` |
| --- | --- | ---: | ---: | ---: | ---: |
| `objective` | `disable` | `0` | `0` | `1.00` | `0.00` |
| `white-prep` | `white_side_analysis` | `2700` | `100` | `1.00` | `0.00` |
| `black-prep` | `black_side_analysis` | `2700` | `100` | `1.00` | `0.00` |
| `must-win-white` | `white_side_analysis` | `2600` | `150` | `0.50` | `-0.50` |
| `must-win-black` | `black_side_analysis` | `2600` | `150` | `0.50` | `-0.50` |
| `armageddon-white` | `white_side_analysis` | `2600` | `200` | `0.00` | `-1.00` |

Custom overrides are also supported via `chess-cloud bridge contempt --mode ... --elo ... --contempt ... --objectivity ... --draw-score ...` or `POST /lc0/contempt`.
