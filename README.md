# Talon

**Talon** is a fast, lightweight desktop chess database manager, opening repertoire workbench, and cloud engine client for Windows, macOS, and Linux.

- **~0.2 s cold startup** and **~30 MB Rust backend**.
- **Zero lock-in:** stores personal repertoires in standard `.pgn`, indexes multi-million-game reference databases into a fast binary Zobrist index, and connects to raw cloud servers at market rates.

---

## Core Features

### Database Manager & Multi-Million-Game Reference Tree
- **Instant Position Lookups:** Sub-50 ms Zobrist opening tree & game lookups across 10M–17M+ game reference databases.
- **Personal `MyWork` Workspace:** Organize repertoires and game collections in grouped database/board tabs, preview full variation trees inline, sort/filter across one or all databases, and manage files with right-click tools.
- **Import `.cbh` / `.2cbh` & Weekly TWIC Updates:** Read-only CLI tools convert personal `.cbh`/`.2cbh` files to annotated `.pgn` or index large reference databases directly, plus pull and deduplicate weekly TWIC issues.

### Opening Preparation & Analysis
- **Transposition & Coverage Radar:** Live `⇄ in MyWork` indicator shows every repertoire file that reaches the current position, so you can spot transpositions and gaps immediately.
- **Full Variation Tree & Editing:** Nested variations, move annotations, before/after comments, null moves, threat-flip, and clean in-place saving.
- **Compare Moves Sandbox:** Compare two candidate moves side-by-side with live engine analysis to spot tactical and positional differences quickly.
- **Sync Online Games:** 1-click import from **Chess.com** and **Lichess** APIs into a local database, including a dedicated **Titled Tuesday** filter.

### Cloud Engine Bridge
- **1-Click Marketplace & Pareto Ranking:** Browse Vast.ai machines ranked on speed, cost, location, and fast-boot NVMe/network speed, with 1-click presets.
- **Automatic SSH Tunnel & Billing Safety:** Connects silently in the background, includes a live **Disconnect / Stop / Destroy** control bar, auto-destroys after 60 minutes of inactivity, and cleans up managed instances when you close Talon.
- **Stockfish + Lc0:** Pre-baked public Docker image with auto-selected Stockfish, GPU CUDA-FP16 Lc0, 1-click Contempt profiles, and automatic multi-engine CPU budgeting so concurrent engines never overload the server.

---

## Cloud Engine Speed & Pricing Comparison

*Vast.ai numbers below were measured live on Stockfish dev; competitor pricing reflects published rates.*

| Provider / Setup | Speed | Cost / Hour | Notes |
| --- | --- | ---: | --- |
| **Talon + Vast.ai** | **~20 MN/s** | **~\$0.24 / hr** | Measured live; ~55s cold / ~33s warm boot |
| **Talon + Vast.ai** | **~35–40 MN/s** | **~\$1.34–\$1.40 / hr** | Measured live; ~50–75s cold boot |
| **Talon + Vast.ai** | **~170 MN/s** | **~\$1.94 / hr** | Measured live; ~88 MN/s per \$1 |
| **Chess.ceo** | **~80 – 250 MN/s** | **~\$1.30 – \$2.60 / hr** | €0.02/min, €0.04/min; ~15s boot |
| **ChessBase Engine Cloud** | ~38 – 90 MN/s | **~\$2.20 – \$5.60 / hr** | ~\$0.10/Ducat |
| **Chessify** | 128t – 320t | **\$6.00 – \$12.00 / hr** | 10–20 coins/min |

---

## Quick Start

All core features work **100% offline with zero setup**:

1. Download the newest version from the [Releases](https://github.com/awonder676/chess-cloud/releases) page: run the setup, or extract the zip anywhere.
2. Open **Talon** from the Start menu, or double-click **`Talon.exe`** in the extracted folder.
3. Stockfish is included. Add other engines from the engine menu.
4. Import a `.cbh`/`.2cbh` reference database or connect a Vast.ai / SSH server anytime — neither is required to use Talon.

### Importing `.cbh` / `.2cbh` Databases & TWIC
Included in the release zip is **`chess-cloud-cli.exe`** plus `scripts/convert-cbh-folder.ps1`:
- **Large Reference DBs:** Index `.cbh`/`.2cbh` files directly into Talon's fast binary Zobrist DB:
  ```powershell
  .\chess-cloud-cli.exe db build-cbh "YourRefDB.2cbh" --out data\db --threads 8
  ```
  *Expected time:* **~10–20 minutes** for a 10M–17M game database on a modern NVMe SSD.
- **Personal Repertoires & Folders:** Convert a single file with `db cbh-to-pgn`, or batch-convert an entire folder in seconds with `.\scripts\convert-cbh-folder.ps1`.
- **Weekly TWIC Updates:**
  ```powershell
  .\chess-cloud-cli.exe db update-twic 1600 1610 --out data\db
  ```

For full setup instructions, see **[GUIDE.md](GUIDE.md)**.

---

## Building from Source

Requires [Rust](https://rustup.rs/):

```bash
git clone https://github.com/awonder676/chess-cloud.git
cd chess-cloud
cargo build --release -p chess-cloud-bridge -p chess-cloud-cli
cargo build --release --manifest-path crates/chess-cloud-desktop/Cargo.toml
```

To build and verify a clean Windows release package:
```powershell
.\scripts\package-release.ps1
```

Contributors and AI coding agents should also review **[AGENTS.md](AGENTS.md)** for Talon's product vision, clean-machine requirements, and engineering principles.

| Crate / Path | Purpose |
| --- | --- |
| `crates/chess-cloud-desktop` | Native desktop shell with instant startup and unsaved-board close protection |
| `crates/chess-cloud-bridge` | Local & cloud Rust HTTP/WS server |
| `crates/chess-cloud-db` | Fast binary Zobrist reference database engine + `.cbh`/`.2cbh`/`.pgn`/TWIC indexer |
| `crates/chess-cloud-cli` | CLI for database indexing, `.cbh` → `.pgn` conversion, TWIC updates, and Vast.ai control |
| `crates/chess-cloud-core` | Shared UCI parser, Lc0 Contempt profiles, Vast.ai models, and protocol types |
| `web/` | Zero-build desktop & mobile chess analysis/database UI |
| `docker/` | Pre-baked cloud engine Docker image |
