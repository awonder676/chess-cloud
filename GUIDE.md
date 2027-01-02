# Talon — User Guide, ChessBase Migration & Cross-Platform Build

**Talon** is a fast, low-RAM desktop & web chess analysis, opening repertoire, and database workspace built in Rust (`axum` + `tao`/`wry` + `gigachess`).

---

## 1. Quick Start & Key Features

- **Databases Home (`Home`):**
  - Open any `.pgn` database standalone in its own tab (no forced board tabs).
  - **Right-click any database** for:
    - **Open** · **🌲 Opening Reference Tree** (opens a temporary 0-RAM opening tree for just that DB on a new board)
    - **🔍 Search (`Ctrl+F`)** · **📋 Copy Database (PGN)** · **⬇ Export `.pgn`**
    - **⚙ Properties** (safely rename file & pick a custom icon)
    - **👁 Hide / Unhide** · **🗑 Move to Recently Deleted** (auto-flushes after 14 days, restorable anytime)
  - **☁ Sync:** The **Lichess** and **Chess.com** tabs pull your own games from the free public APIs into a local `MyWork` PGN database, tagging **Titled Tuesday** games and adding only what is new on a re-sync. The **Lichess Broadcasts** tab gets recent tournament games.
  - **Titled Tuesday games:** type `Titled Tuesday` in the event box of any open database, or use Ctrl+F.
  - **Latest games:** press **Get latest games** in **Sync** → **Lichess Broadcasts**, or in Find games (`Ctrl+F`), to download recent tournament games from Lichess's official broadcasts. They stay in their own small file (`data/live/latest-games.bin`), show above the other results, and work offline. Unfinished games are left out of opening statistics, and a game is shown once when TWIC also brings it.
  - **Opponent dossier:** type a name on Home and press **Dossier**. **Results and openings** uses your reference database. **How they play** gets the player's tournament games of the last 12 months from Lichess's broadcasts, with clocks and evaluations, and your Stockfish checks them. It shows time pressure, mistakes, out of book moments, kinds of games and skills, next to the opponents in the same games. The games are kept in `data/players/` and work offline.
- **Board & Analysis Workspace:**
  - **Engines:** Local Stockfish & Lc0 spawn lazily on demand (0 MB idle) and auto-unload when toggled off or when closing a board. Connect to **Vast.ai** cloud engines in 1 click via **Cloud / SSH**. The rental ends when its timer runs out or you close Talon.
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

1. **Huge Reference Databases (MegaBase, 10M+ games) → Direct Zobrist Index (recommended):**
   Instead of converting a 15M-game MegaBase to a giant `.pgn`, index it directly into Talon's fast binary Zobrist DB (`data/db/`):
   ```powershell
   .\chess-cloud-cli.exe db build-cbh "C:\path\to\Mega2025.2cbh" --out data\db --threads 8
   ```
   *(You can also keep it updated weekly via TWIC: `.\chess-cloud-cli.exe db update-twic 1600 1610 --out data\db`)*
   *(Updates add games to a small recent index and leave the big one alone. `.\chess-cloud-cli.exe db merge --out data\db` joins the two. It is rarely needed, takes about a minute and needs about 7 GB free for 17 million games.)*

2. **Convert a Single `.cbh` / `.2cbh` Database → Full Annotated `.pgn`:**
   ```powershell
   .\chess-cloud-cli.exe db cbh-to-pgn "C:\path\to\MyRepertoire.2cbh" "data\MyWork\MyRepertoire.pgn"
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
  - On `Home`, right-click any database → **⬇ Export `.pgn` File** (or grab the `.pgn` directly from `data/MyWork/`), then double-click or drag the `.pgn` into ChessBase.
  - Or right-click → **📋 Copy Database (PGN)** to copy the raw PGN text to your clipboard to share or paste.
- **Single Game / Study:**
  - Click **📋 PGN** in the Notation toolbar (copies the full annotated PGN with variations, comments, NAGs, and `[%cal]`/`[%csl]` arrows) → in ChessBase press `Ctrl+V` on an open board or database.
  - Or click the **Download (⬇)** button in the top-right header to save a standalone `.pgn` file.

---

## 3. Setting Up Cloud Engines (Vast.ai & Any Linux/RunPod Box)

Talon lets you rent raw cloud CPU/GPU servers directly at market rates (**~\$0.20–\$0.40/hr** for ~20–35 MN/s, or **~\$1.90/hr** for a 384-thread **~170 MN/s** EPYC Genoa mega box) using our public pre-baked Docker image (`ghcr.io/awonder676/chess-cloud-engine:latest`).

### Part A: One-Time Vast.ai Setup (~5 minutes)

1. **Create an account & add credit:** Sign up at [vast.ai](https://vast.ai) and add \$5–\$10 of credit (lasts dozens of hours).
2. **Add an SSH Key (so Talon can tunnel securely with 1 click):**
   - Open PowerShell (Windows) or Terminal (macOS/Linux) and run:
     ```bash
     ssh-keygen -t ed25519
     ```
     *(Just press **Enter** 3 times to accept the default path and no passphrase.)*
   - Print your **public** key:
     - **Windows PowerShell:** `Get-Content $env:USERPROFILE\.ssh\id_ed25519.pub`
     - **macOS / Linux:** `cat ~/.ssh/id_ed25519.pub`
   - Copy the single line starting with `ssh-ed25519 ...` and paste it into **Vast.ai → Account → SSH Keys → Add SSH Key**. *(Always paste the `.pub` public key — never your private key!)*
3. **Connect your Vast.ai API Key in Talon:**
   - Copy your API key from **Vast.ai → Account → API Key**.
   - In Talon, click **Cloud / SSH** (top-right) → **API Key & Manual SSH** tab → paste your key → click **Save Key**.
   - *(Stored in `data/.vast_api_key` on your machine only; never uploaded or committed. On Windows it is encrypted for your Windows account, so paste the key again on another PC.)*

### Part B: Renting & Connecting in 1 Click

1. Click **Cloud / SSH** → **Marketplace** tab → pick a preset (**⚡ Budget**, **★ Balanced (Pareto)**, **🚀 High Speed**, or **🔥 Mega Box**) or click **↻ Refresh**.
2. **How to pick a fast, cheap box (real measured speeds):**
   - **Budget (~\$0.20–\$0.40/hr):** 16t Ryzen 9 7950X or 64t EPYC — **~20–35 MN/s** Stockfish, ~50–60s cold boot.
   - **High Speed (~\$1.30–\$1.50/hr):** 64–128t EPYC Genoa / Xeon — **~35–60 MN/s**, ~50–75s cold boot.
   - **Mega Box (~\$1.90–\$3.00/hr):** 192–384t Dual EPYC 9654 Genoa — **~100–170 MN/s**, ~70s cold boot.
   - **Fast-boot tip:** Keep **Min Down ≥ 500 Mbps** and **Min Disk ≥ 1000 MB/s** (NVMe) — slow disks (< 500 MB/s) can triple first-boot time.
3. Click **▶ Launch** on a box → Talon switches to **My Instances**, waits for **Running** (~50–75s on NVMe hosts), and opens the background SSH tunnel automatically.
4. Use the **Cloud Instance Control Bar** in the Engines pane anytime to **Disconnect**, **Stop (Save)** (pauses compute billing; warm restarts take ~20–35s), or **Destroy** (\$0/hr).

### Billing Safety (No Surprise Overnight Bills)
- **Auto-shutdown timer:** A timer ends each cloud rental after **60 minutes**, even while it is analysing. You get a warning 5 minutes before, can click **+60m** anytime, and can turn the timer off.
- **Auto-destroy on exit:** When you close Talon, it automatically destroys instances you rented through Talon so billing stops immediately.
- **If your PC loses power or internet:** The cloud box ends itself after 3 minutes without Talon, or after 5 minutes if Talon has not connected since the box started. You can choose 3, 5, 10 or 30 minutes in Settings. Sleep, a lost connection or pressing Disconnect also count. While Talon is connected, the box never ends itself this way, however long the analysis is. Talon warns you if a box cannot do this, such as one rented with an older version.
- You can also click **Destroy** directly inside **Cloud / SSH → My Instances** whenever you're done.

### Part C: Using RunPod, Hetzner, or Any Other Linux Box (Manual SSH)
Talon isn't locked to Vast.ai — it works with **any** server that can run Docker + SSH:
1. On your server (RunPod, Hetzner, AWS, home Linux PC), run our public engine container:
   ```bash
   docker run -d -p 127.0.0.1:8787:8787 ghcr.io/awonder676/chess-cloud-engine:latest
   ```
2. In Talon, open **Cloud / SSH → API Key / SSH** tab and paste your server's SSH string (e.g. `ssh -p 2222 root@your-server-ip`).
3. Talon generates the exact local tunnel command (`ssh -N -L 8788:127.0.0.1:8787 ...`). Run it in a terminal, then click **Connect Manual URL** (`http://127.0.0.1:8788`).

---

## 4. Compiling from Source (Windows, macOS, Linux)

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

## 5. Data Storage, Updating, Backups & Troubleshooting

### Required vs. Optional Components

| Component | Required? | Notes |
| --- | --- | --- |
| `Talon.exe`, `chess-cloud-bridge.exe`, `web/` | **Required** | Must stay together in the extracted Talon folder. |
| Microsoft Edge WebView2 Runtime (Windows) | **Required** | Pre-installed on Windows 10/11; Talon displays a download link if missing. |
| Personal `.pgn` files (`MyWork/`) | Optional | Create new databases inside Talon or import existing `.pgn`/`.cbh`/`.2cbh` files. |
| Local Reference DB (`db/`) | Optional | Built-in starter opening book works offline with zero reference DB attached. |
| Sample databases | Included | Added only to a brand-new library: 1,000 recent games between top players to search, a small `Sample Database`, and empty `My Games` and `OnlineGames`. Right-click one to hide or delete it. Your own reference database takes the place of the sample one. Sources are in `starter/SOURCES.txt`. |
| Local Engines (`engines/stockfish.exe`, `lc0.exe`) | Optional | Drop into `engines/` or configure in `desktop_settings.json`. Zero RAM when absent/off. |
| Vast.ai / Cloud SSH | Optional | Only needed if you want remote high-core cloud engine analysis. |

### Where Talon Stores Your Data (Portable vs. Per-User Mode)

Talon resolves its writable data directory in this order:
1. **`TALON_DATA_DIR` environment variable** (if explicitly set).
2. **Portable / Local `data/` mode:** If `portable.txt` exists next to `Talon.exe`, OR a writable `data/` folder already exists next to `Talon.exe` (default for extracted portable zips), Talon stores `MyWork/`, `db/`, `desktop_settings.json`, and optional `.vast_api_key` inside `./data/`.
3. **Standard Per-User mode:** If `Talon.exe` is installed in a read-only folder (e.g., `C:\Program Files\Talon`) or has no local `data/` folder, Talon stores user data in `%LOCALAPPDATA%\Talon\data` (Windows) or `~/.local/share/talon` (macOS/Linux).

You can also point Talon at custom workspace or reference DB folders (such as a second drive) via `desktop_settings.json`:
```json
{
  "disable_gpu": false,
  "stockfish_hash_mb": 128,
  "stockfish_threads": 0,
  "mywork_dir": "D:\\Chess\\MyWork",
  "db_dir": "D:\\Chess\\RefDB"
}
```
*(Setting `"stockfish_threads": 0` or omitting it auto-detects CPU cores. If a custom `mywork_dir` on a removable drive is temporarily disconnected, Talon will warn in logs and will NOT silently create a new empty workspace elsewhere.)*

### Updating Talon Without Losing Data

- **Installed with setup.exe:** Close Talon and run the newer setup. Your data is kept in `%LOCALAPPDATA%\Talon\data`, and uninstalling Talon leaves it there too.
- **Portable zip installs:** Extract the new release zip into a new folder, then copy your existing `data/` folder (and `engines/` folder, if used) into the new folder — or overwrite only `Talon.exe`, `chess-cloud-bridge.exe`, `chess-cloud-cli.exe`, and `web/`, leaving `data/` and `engines/` untouched.
- **Per-user installs:** Replace the application binaries/files in your install folder; your user data in `%LOCALAPPDATA%\Talon\data` and browser state in `%LOCALAPPDATA%\Talon\webview` remain intact.

### Backing Up & Restoring User Data

- **To back up:** Copy your `data/MyWork/` folder (standard `.pgn` files) and `data/desktop_settings.json`. *(You do not need to back up `data/db/` if you still have the original `.cbh`/`.pgn` source, since the index can be rebuilt, and never share `data/.vast_api_key`.)*
- **To restore:** Copy `MyWork/` and `desktop_settings.json` back into your Talon data directory and launch Talon.

### Troubleshooting Startup Issues

- **"Missing Application Component" / "Missing Interface Assets":** Re-extract the full release zip so `Talon.exe`, `chess-cloud-bridge.exe`, and the `web/` folder sit together in the same directory.
- **"WebView2 Runtime Required" (Windows):** Download and install the Microsoft Edge WebView2 Evergreen Standalone Installer from `https://developer.microsoft.com/en-us/microsoft-edge/webview2/`.
- **Port 8787 already in use:** Talon automatically checks whether the listener on `127.0.0.1:8787` is a compatible Talon bridge for the same workspace. If another application is using port 8787 (or another Talon workspace is running), Talon automatically picks a free localhost port and runs cleanly without interfering with the other process.
- **"Backend Startup Failed":** The message shows the reason, which is also saved in `backend-errors.log` in your Talon data folder.
- **Local engine not detected:** Place `stockfish.exe` (and/or `lc0.exe` + `.pb.gz` weights) inside `engines/` next to `Talon.exe` (or inside `<data_dir>/engines/`), or set `stockfish_bin` / `lc0_bin` in `desktop_settings.json`.

### For AI Coding Agents

Read [AGENTS.md](AGENTS.md) at the repository root before making changes or configuring Talon. It documents Talon's product vision, clean-machine requirements, data boundaries, and performance budgets.

---

## 6. Packaging & Publishing a GitHub Release

### Automated Allowlist Release Packaging (Windows)

Run the automated packaging script from the repository root:
```powershell
.\scripts\package-release.ps1
```
*(Pass `-SkipBuild` to package already-compiled release binaries, or `-Portable` to include `portable.txt`.)*

The script stages only allowlisted executables, `web/` assets, docs, and import scripts into `dist/Talon-v<version>-windows-x64/`, automatically fails if any personal `.pgn`/`.cbh`/index/credential/settings/build files are detected, and creates `dist/Talon-v<version>-windows-x64.zip`. It also creates `dist/Talon-v<version>-windows-x64-setup.exe` with Inno Setup 7 (`winget install JRSoftware.InnoSetup.7`); pass `-NoSetup` to skip it.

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
