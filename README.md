# Talon

**Talon** is a fast, lightweight chess database and opening preparation app with local and cloud engines. It runs on Windows, and you can build it from source on macOS and Linux.

- Opens in about half a second and stays fast with millions of games.
- Saves your work as standard `.pgn` files that open in any chess program.
- Works offline without an account.

---

## Core Features

### Database Manager & Reference Tree
- Search a reference database of millions of games by position and see how each move has scored.
- Import ChessBase `.cbh` and `.2cbh` databases or PGN files from inside the app.
- Find games by player, with results as you type. You can ignore colors or show only classical games.
- Download the latest tournament games from Lichess broadcasts and keep them for offline use.
- Keep your repertoires and game collections in folders, and open several databases and boards in tabs.

### Opening Preparation & Analysis
- Prepare against an opponent by browsing their games with White or Black as an opening tree.
- See which of your own files already reach the position on the board, including by transposition.
- Annotate games with nested variations, comments and move symbols.
- Compare two candidate moves side by side with the engine running on both.
- Sync your games from Chess.com and Lichess, with a filter for Titled Tuesday.
- Use the included Stockfish or add your own UCI engines, and save a profile for each setup.

### Cloud Engines
- Rent a fast machine on Vast.ai from inside Talon and pay the market rate. Presets help you choose by speed and price.
- Run Stockfish and Lc0 on the same machine, with contempt profiles for Lc0.
- Talon reconnects by itself if the connection drops.
- Closing Talon destroys the machines it rented so they stop costing money. You can choose to stop them or leave one running.
- A timer ends each rental after an hour. You can add more time or turn the timer off.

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

1. Download the newest version from the [Releases](https://github.com/awonder676/chess-cloud/releases) page. Run the setup, or extract the zip anywhere.
2. Open **Talon** from the Start menu, or double-click **`Talon.exe`** in the extracted folder.
3. Start analyzing. Stockfish is included.
4. Import your databases or connect a cloud engine whenever you want. Talon works without either.

### Importing `.cbh` / `.2cbh` Databases & TWIC
Click **Import** on the databases screen and pick your files. A very large reference database can take 10 to 20 minutes to import.

Talon also comes with a command-line tool, **`chess-cloud-cli.exe`**. Run these from the extracted Talon folder.

- Index a large reference database:
  ```powershell
  .\chess-cloud-cli.exe db build-cbh "YourRefDB.2cbh" --out data\db --threads 8
  ```
- Convert a whole folder of ChessBase files to PGN with `.\scripts\convert-cbh-folder.ps1`.
- Add weekly TWIC issues to your reference database:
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

Contributors and AI coding agents should also review **[AGENTS.md](AGENTS.md)** for Talon's product vision and engineering principles.

| Crate / Path | Purpose |
| --- | --- |
| `crates/chess-cloud-desktop` | Desktop app window |
| `crates/chess-cloud-bridge` | Local and cloud server |
| `crates/chess-cloud-db` | Reference database and importers |
| `crates/chess-cloud-cli` | Command-line tool |
| `crates/chess-cloud-core` | Code shared by the other crates |
| `web/` | User interface |
| `docker/` | Cloud engine Docker image |
