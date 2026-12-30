# Talon

**Talon** is a fast, lightweight desktop chess database manager, opening repertoire workbench, and cloud engine client for Windows, macOS, and Linux.

- **~0.2 s cold startup** and **~30 MB Rust backend** (~280 MB total idle with UI — comparable to classic native desktop databases; engines spawn lazily at 0 MB idle and auto-unload when closed).
- **Zero lock-in:** stores personal repertoires in standard `.pgn`, indexes multi-million-game reference databases into a fast binary Zobrist index, and connects to raw cloud servers (Vast.ai, RunPod, Hetzner, or any Linux SSH host) at market rates.

---

## Core Features

### Database Manager & Multi-Million-Game Reference Tree
- **Instant Position Lookups:** Sub-50 ms Zobrist opening tree & game lookups across 10M–17M+ game reference databases (with smart continuation fallback past move 20).
- **Personal `MyWork` Workspace:** Organize repertoires and game collections in grouped database/board tabs, preview full variation trees inline, sort/filter across one or all databases (`Ctrl+F`), and manage files with right-click tools (rename, hide, 14-day Recently Deleted trash, export, and temporary per-DB opening trees).
- **Import `.cbh` / `.2cbh` & Weekly TWIC Updates:** Read-only CLI tools (`chess-cloud-cli.exe`) convert personal `.cbh`/`.2cbh` files to annotated `.pgn` or index large reference databases directly, plus pull and deduplicate weekly TWIC issues.

### Opening Preparation & Analysis
- **Transposition & Coverage Radar:** Live `⇄ in MyWork` indicator shows every repertoire file that reaches the current position, so you can spot transpositions and gaps immediately.
- **Full Variation Tree & Editing:** Nested variations, move annotations (`!!`, `!`, `!?`, `?!`, `?`, `??`, `+-`, `±`, `=`, `∞`, `=∞`, `⇄`), before/after comments, null moves (`Ctrl+Alt+0`), threat-flip (`X`), and clean in-place saving (`Ctrl+S`).
- **Compare Moves Sandbox:** Compare two candidate moves side-by-side with live engine analysis to spot tactical and positional differences quickly.
- **Sync Online Games:** 1-click import from **Chess.com** and **Lichess** APIs into a local database, including a dedicated **Titled Tuesday** filter.

### Cloud Engine Bridge (Vast.ai / RunPod / Any Linux Box)
- **1-Click Marketplace & Pareto Ranking:** Browse Vast.ai machines ranked on speed, cost, location, and fast-boot NVMe/network speed, with 1-click presets (**Budget**, **Balanced**, **High Speed**, **Mega Box**).
- **Automatic SSH Tunnel & Billing Safety:** Connects silently in the background, includes a live **Disconnect / Stop (Save) / Destroy** control bar, auto-destroys after 60 minutes of inactivity (with 5-minute warning), and cleans up managed instances when you close Talon.
- **Stockfish + Lc0 (Contempt / Maia / Compact Nets):** Pre-baked public Docker image (`ghcr.io/awonder676/chess-cloud-engine:latest`) with auto-selected Stockfish (`avx2` / `avx512` / `vnni512`), GPU CUDA-FP16 Lc0 (`t1-256x10` Contempt + `maia-1900`), 1-click Contempt profiles, and automatic multi-engine CPU budgeting so concurrent engines never overload the server.

---

## Cloud Engine Speed & Pricing Comparison

*Vast.ai numbers below were measured live on Stockfish dev (`vnni512`); competitor pricing reflects published rates.*

| Provider / Setup | Speed (Stockfish dev) | Cost / Hour | Notes |
| --- | --- | ---: | --- |
| **Talon + Vast.ai (Budget)** | **~20 MN/s** *(16t Ryzen 9 7950X)* | **~\$0.24 / hr** | Measured live; ~55s cold / ~33s warm boot |
| **Talon + Vast.ai (Mid / High)** | **~35–40 MN/s** *(64–128t EPYC/Xeon)* | **~\$1.34–\$1.40 / hr** | Measured live; ~50–75s cold boot |
| **Talon + Vast.ai (Mega Box)** | **~170 MN/s** *(384t Dual EPYC 9654)* | **~\$1.94 / hr** | Measured live (~72s cold boot); ~88 MN/s per \$1 |
| **Chess.ceo** | **~80 – 250 MN/s** | **~\$1.30 – \$2.60 / hr** | €0.02/min (~80 MN/s), €0.04/min (~250 MN/s); ~15s boot |
| **ChessBase Engine Cloud (Ducats)** | ~38 – 90 MN/s | **~\$2.20 – \$5.60 / hr** | ~\$0.10/Ducat (~22–56 Ducats/hr) |
| **Chessify (Dedicated)** | 128t – 320t | **\$6.00 – \$12.00 / hr** | 10–20 coins/min (shared plans \$8–\$100/mo) |

---

## Quick Start (Windows Portable Release)

All core features (board, notation, variation editing, database manager, local `MyWork` PGN workspace, starter opening book) work **100% offline with zero setup**:

1. Download **`Talon-v0.1.0-windows-x64.zip`** from the [Releases](https://github.com/awonder676/chess-cloud/releases) page and extract it anywhere.
2. Double-click **`Talon.exe`**.
3. *(Optional — Local Engines)* Drop `stockfish.exe` (and/or `lc0.exe` + `.pb.gz` weights) into the `engines/` folder.
4. *(Optional — Reference DB / Cloud)* Import a `.cbh`/`.2cbh` reference database or connect a Vast.ai / SSH server anytime — neither is required to use Talon.

### Importing `.cbh` / `.2cbh` Databases & TWIC
Included in the release zip is **`chess-cloud-cli.exe`** (read-only — never modifies your original files) plus `scripts/convert-cbh-folder.ps1`:
- **Large Reference DBs:** Index `.cbh`/`.2cbh` files directly into Talon's fast binary Zobrist DB:
  ```powershell
  .\chess-cloud-cli.exe db build-cbh "YourRefDB.2cbh" --out data\db --threads 8
  ```
  *Expected time:* **~10–20 minutes** for a 10M–17M game database on a modern NVMe SSD (plan for **~30–45 minutes** on older CPUs or slower drives; one-time build).
- **Personal Repertoires & Folders:** Convert a single file with `db cbh-to-pgn`, or batch-convert an entire folder in seconds with `.\scripts\convert-cbh-folder.ps1`.
- **Weekly TWIC Updates:**
  ```powershell
  .\chess-cloud-cli.exe db update-twic 1600 1610 --out data\db
  ```

For full setup instructions (including step-by-step **Vast.ai SSH setup**, **RunPod/Hetzner manual SSH**, and **building on macOS & Linux**), see **[GUIDE.md](GUIDE.md)**.

---

## Building from Source (Windows / macOS / Linux)

Requires [Rust](https://rustup.rs/) (stable):

```bash
git clone https://github.com/awonder676/chess-cloud.git
cd chess-cloud
cargo build --release -p chess-cloud-bridge -p chess-cloud-cli
cargo build --release --manifest-path crates/chess-cloud-desktop/Cargo.toml
```

To build and verify a clean Windows release package (`dist/Talon-v<version>-windows-x64.zip`):
```powershell
.\scripts\package-release.ps1
```

Contributors and AI coding agents should also review **[AGENTS.md](AGENTS.md)** for Talon's product vision, clean-machine requirements, and engineering principles.

| Crate / Path | Purpose |
| --- | --- |
| `crates/chess-cloud-desktop` | Native desktop shell (`Talon`) with instant startup and unsaved-board close protection |
| `crates/chess-cloud-bridge` | Local & cloud Rust HTTP/WS server (Stockfish + Lc0 multi-engine budgeter, `MyWork`, Zobrist DB, Vast.ai API + SSH tunnel) |
| `crates/chess-cloud-db` | Fast binary Zobrist reference database engine + `.cbh`/`.2cbh`/`.pgn`/TWIC indexer |
| `crates/chess-cloud-cli` | CLI for database indexing, `.cbh` → `.pgn` conversion, TWIC updates, and Vast.ai control |
| `crates/chess-cloud-core` | Shared UCI parser, Lc0 Contempt profiles, Vast.ai models, and protocol types |
| `web/` | Zero-build desktop & mobile chess analysis/database UI |
| `docker/` | Pre-baked cloud engine Docker image (`ghcr.io/awonder676/chess-cloud-engine:latest`) |
