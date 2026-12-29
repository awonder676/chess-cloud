# Talon — User Guide, ChessBase Migration & Cross-Platform Build

**Talon** is a fast, low-RAM desktop & web chess analysis, opening repertoire, and database workspace built in Rust (`axum` + `tao`/`wry` + `gigachess`).

---

## 1. Quick Start & Key Features

- **Databases Home (`All Databases`):**
  - Open any `.pgn` database standalone in its own tab (no forced board tabs).
  - **Right-click any database** for:
    - **Open** · **🌲 Opening Reference Tree** (opens a temporary 0-RAM opening tree for just that DB on a new board)
    - **🔍 Search (`Ctrl+F`)** · **📋 Copy Database (PGN)** · **⬇ Export `.pgn`**
    - **⚙ Properties** (safely rename file & pick a custom icon)
    - **👁 Hide / Unhide** · **🗑 Move to Recently Deleted** (auto-flushes after 14 days, restorable anytime)
  - **☁ Sync Online Games:** Pulls your Chess.com and Lichess games directly from the free public APIs into a local `MyWork` PGN database, auto-tagging **Titled Tuesday** games and deduplicating on re-sync.
  - **🏆 Titled Tuesday** chip: 1-click filter inside any open database.
- **Board & Analysis Workspace:**
  - **Engines:** Local Stockfish & Lc0 spawn lazily on demand (0 MB idle) and auto-unload when toggled off or when closing a board. Connect to **Vast.ai** cloud engines in 1 click via **Cloud / SSH** with automatic idle/exit destroy guardrails.
  - **Twin-Board Compare (`⇄`):** Split-CPU dual Stockfish with tandem **Link Moves** and **Sandbox / What-If (`✎`)** mode.
  - **🎨 Board & Appearance Studio:** 10 board themes (including Mahogany & Walnut wood grain), 5 piece styles, 6 table surfaces, and 6 Light/Dark app themes.
  - **⚙ General Settings:** Toggle **Low-RAM Mode** (`--disable-gpu` on WebView2, saves ~90–100 MB), auto-unload engines, Stockfish hash size, debounced auto-save, ECO display, and vertical left sidebar tabs (`◧`).

### Useful Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `←` / `→` / `Home` / `End` | Step backward / forward / start / end |
| `Ctrl+S` | Save current game in-place (or open Save As if new) |
| `Ctrl+F` | Context-aware Search & Position/FEN Filter |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / Redo notation edits |
| `Ctrl+Y` | Delete current variation |
| `Alt+↑` | Promote current variation |
| `]` | Truncate remaining moves after current move |
| `X` | Flip side-to-move Threat Analysis (Stockfish) |
| `Ctrl+Alt+0` | Insert Null Move (`--`) into notation |
| `Space` | Play top engine move |
| `C` | Focus comment box |
| `F` | Flip board |
| `Ctrl+PageUp` / `Ctrl+PageDown` | Load Previous / Next game in open database (wraps around) |

---

## 2. Transferring Games Between ChessBase and Talon

Talon stores all personal databases as standard multi-game `.pgn` files inside `data/MyWork/` (supporting nested folders, full variation trees, comments, NAGs, and ChessBase/Lichess `[%cal]`/`[%csl]` arrows & colored squares).

### ChessBase → Talon (Programmatic CLI — Fast, Read-Only, Supports `.cbh` & `.2cbh`)

Talon includes a built-in Rust CLI (`chess-cloud-cli.exe`) that reads ChessBase `.cbh` and `.2cbh` databases **read-only** directly (never modifying your original files):

1. **Huge Reference Databases (MegaBase, Baza, 10M+ games) → Direct Zobrist Index (recommended):**
   Instead of converting a 15M-game MegaBase to a giant `.pgn`, index it directly into Talon's fast binary Zobrist DB (`data/db/`):
   ```powershell
   .\chess-cloud-cli.exe db build-cbh "C:\path\to\Mega2025.2cbh" --out data\db --threads 8
   ```
   *(You can also keep it updated weekly via TWIC: `.\chess-cloud-cli.exe db update-twic 1600 1610 --out data\db`)*

2. **Convert a Single `.cbh` / `.2cbh` Database → Full Annotated `.pgn`:**
   ```powershell
   .\chess-cloud-cli.exe db cbh-to-pgn "C:\path\to\TotalRepertoire.2cbh" "data\MyWork\TotalRepertoire.pgn"
   ```

3. **Batch-Convert an Entire `MyWork` Folder of `.cbh`/`.2cbh` Files:**
   ```powershell
   .\scripts\convert-cbh-folder.ps1 -SourceDir "C:\Users\you\Documents\ChessBase\MyWork" -DestDir "data\MyWork"
   ```

### ChessBase → Talon (Manual Export via ChessBase GUI)

1. In **ChessBase**, open the database (`.cbh` / `.cbv` / `.2cbh`) you want to transfer.
2. Select all games (`Ctrl+A`), then right-click → **Output** → **Selection to Text File** → choose **PGN** (keep **Variations**, **Commentary**, and **Graphic Symbols** checked).
3. Copy or drag the exported `.pgn` file(s) into `<talon-folder>/data/MyWork/` and click **↻ Refresh** in Talon.

### Talon → ChessBase (Export back to ChessBase)

- **Whole Database:**
  - In `All Databases`, right-click any database → **⬇ Export `.pgn` File** (or grab the `.pgn` directly from `data/MyWork/`), then double-click or drag the `.pgn` into ChessBase.
  - Or right-click → **📋 Copy Database (PGN)** to copy the raw PGN text to your clipboard to share or paste.
- **Single Game / Study:**
  - Click **📋 PGN** in the Notation toolbar (copies the full annotated PGN with variations, comments, NAGs, and `[%cal]`/`[%csl]` arrows) → in ChessBase press `Ctrl+V` on an open board or database.
  - Or click the **Download (⬇)** button in the top-right header to save a standalone `.pgn` file.

---

## 3. Compiling from Source (Windows, macOS, Linux)

### Common Prerequisites (All Platforms)
- **Rust toolchain (1.80+):** Install via [rustup.rs](https://rustup.rs/)
- **Stockfish (optional, for local analysis):** Place the binary at `engines/stockfish` (`engines/stockfish.exe` on Windows) or set `STOCKFISH_BIN`.

---

### Windows (x86_64)

1. **Prerequisites:**
   - Install **Visual Studio Build Tools** with the **Desktop development with C++** workload (MSVC `link.exe` + Windows SDK).
   - Microsoft Edge **WebView2 Runtime** (pre-installed on Windows 10/11).
2. **Build both release binaries:**
   ```powershell
   cargo build --release -p chess-cloud-bridge
   cargo build --release --manifest-path crates/chess-cloud-desktop/Cargo.toml
   Copy-Item crates\chess-cloud-desktop\target\release\chess-cloud.exe Talon.exe -Force
   ```
3. **Run:**
   - Double-click `Talon.exe` (it automatically launches `target\release\chess-cloud-bridge.exe` on `127.0.0.1:8787` and terminates it cleanly on exit).

---

### macOS (Apple Silicon `aarch64` & Intel `x86_64`)

1. **Prerequisites:**
   - Install Xcode Command Line Tools:
     ```bash
     xcode-select --install
     ```
   - macOS uses the built-in system **WKWebView** (no extra browser runtime needed).
2. **Build both release binaries:**
   ```bash
   cargo build --release -p chess-cloud-bridge
   cargo build --release --manifest-path crates/chess-cloud-desktop/Cargo.toml
   ```
3. **Package / Run:**
   ```bash
   cp crates/chess-cloud-desktop/target/release/chess-cloud ./Talon
   ./Talon
   ```
   - *Optional Stockfish via Homebrew:* `brew install stockfish` (Talon auto-detects `/opt/homebrew/bin/stockfish` and `/usr/local/bin/stockfish`).

---

### Linux (Ubuntu / Debian / Fedora / Arch)

1. **Prerequisites (GTK3 + WebKitGTK for `tao`/`wry`):**
   - **Ubuntu / Debian:**
     ```bash
     sudo apt update
     sudo apt install -y build-essential pkg-config libssl-dev libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
     ```
   - **Fedora:**
     ```bash
     sudo dnf install -y gcc pkg-config openssl-devel gtk3-devel webkit2gtk4.1-devel
     ```
   - **Arch Linux:**
     ```bash
     sudo pacman -S --needed base-devel pkgconf openssl gtk3 webkit2gtk-4.1
     ```
2. **Build both release binaries:**
   ```bash
   cargo build --release -p chess-cloud-bridge
   cargo build --release --manifest-path crates/chess-cloud-desktop/Cargo.toml
   ```
3. **Run:**
   ```bash
   cp crates/chess-cloud-desktop/target/release/chess-cloud ./talon
   ./talon
   ```
   - *Headless / Web-only mode (no GTK required):* You can always run just `target/release/chess-cloud-bridge` and open `http://127.0.0.1:8787` in any browser.

---

## 4. Packaging & Publishing a GitHub Release

### Minimum Portable Bundle Layout (per OS)

Zip up these files together so anyone can unzip and double-click `Talon`:

```text
Talon-v0.1.0-windows-x64/
├── Talon.exe                   # from crates/chess-cloud-desktop/target/release/chess-cloud.exe
├── chess-cloud-bridge.exe      # from target/release/chess-cloud-bridge.exe
├── web/                        # copy of the web/ directory
└── engines/                    # (optional) stockfish.exe
```

*(Never include your personal `data/` folder or `data/.vast_api_key` in a release zip!)*

### Creating the Release on GitHub

**Option A — GitHub Web UI (easiest):**
1. Go to your repo on GitHub → click **Releases** (right sidebar) → **Draft a new release**.
2. Click **Choose a tag** → type `v0.1.0` → **Create new tag on publish**.
3. Add a title & release notes, drag-and-drop your `Talon-v0.1.0-windows-x64.zip` into the **Attach binaries** box, and click **Publish release**.

**Option B — GitHub CLI (`gh`):**
```powershell
git tag v0.1.0
git push origin v0.1.0
gh release create v0.1.0 Talon-v0.1.0-windows-x64.zip --title "Talon v0.1.0" --notes "Initial public desktop release."
```

**Option C — Automated Cross-Platform Builds (Windows + macOS + Linux):**
If you want GitHub to automatically compile Windows, macOS, and Linux zips every time you push a `v*` tag, add a `.github/workflows/release.yml` workflow with a `strategy.matrix` over `windows-latest`, `macos-latest`, and `ubuntu-24.04` that runs the exact build commands from Section 3 and uploads the zips via `softprops/action-gh-release`.
