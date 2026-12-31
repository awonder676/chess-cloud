# AGENTS.md — Talon Product Vision & Engineering Principles

This document defines the permanent product direction and engineering principles for **Talon**. Every contributor and AI coding agent working in this repository must treat these requirements as binding across all future development phases.

---

## 1. Product Vision

Talon is a standalone, distributable desktop chess application that any chess player can download and use on their own computer.

**Core qualities:**
- **Extremely fast and lightweight** — preserve sub-second cold startup, low idle RAM/CPU, and instant UI responsiveness.
- **Easy to download, extract, and launch** — zero developer tooling required.
- **Familiar and intuitive for ChessBase users** — preserve muscle memory and established chess database workflows.
- **Built for serious players and opening preparation** — scalable to multi-million-game reference databases and deep repertoire trees.
- **Offline-first** — all core chess, database, and local engine features must work fully offline without any account or internet connection.
- **Portable and accessible data** — prefer open, portable formats (e.g., standard `.pgn`, self-contained binary indexes, readable JSON configs) and clean import from existing ChessBase (`.cbh`/`.2cbh`) and PGN collections.
- **User-agnostic** — completely independent of the author's personal databases, folder structure, credentials, hardware, or machine configuration.
- **Easy to understand and troubleshoot** — clear structure, plain error messages, and clean defaults for both ordinary users and AI coding agents.

**Golden rule:** Treat every feature as something that must work cleanly for a brand-new user on a clean computer, while preserving backward compatibility with existing installations.

---

## 2. First-Run Experience

A completely new user on Windows must be able to:
1. Download the Windows release package.
2. Extract it to any appropriate folder.
3. Double-click `Talon.exe`.
4. Immediately use the core application (board, notation, database manager, local repertoire workspace).
5. Import existing ChessBase (`.cbh`/`.2cbh`) and PGN databases through the graphical interface.
6. Configure local engines and optional cloud services whenever desired.

**Normal users must NEVER need:**
- Rust, Cargo, Python, Node.js, Git, or a development environment
- PowerShell or terminal commands for routine tasks (including importing databases)
- Manual environment variable configuration
- Any specific personal reference database
- A Vast.ai or other cloud account
- An internet connection for core local functionality
- An AI agent to install, configure, or repair the app

Any required OS runtime (such as Microsoft Edge WebView2 on Windows) must be detected gracefully with clear, actionable installation guidance if missing.

---

## 3. Generalization Requirements

Never bake developer-specific or machine-specific assumptions into code, UI labels, defaults, or packaging. Specifically, avoid and eliminate:
- **Hardcoded usernames or player names** (e.g., personal Chess.com/Lichess handles, regexes matching personal names)
- **Personal database names** (e.g., assuming a reference DB is named `Baza` or that specific repertoire files like `TotalRepertoire.pgn` exist)
- **Hardcoded game counts** (e.g., `17M`, `17.3M` in UI labels — always derive counts dynamically from database metadata)
- **Specific preparation folders or local paths** (e.g., `Downloads\stockfish-...`, `Downloads\lc0-v0.32.0-...`, `Documents\ChessBase\...`, hardcoded drive letters `C:\` / `D:\`)
- **Personal engine installations or fixed versions/weights** (e.g., specific filenames like `791556.pb.gz` or fixed backends like `onnx-dml`)
- **Personal account configuration or credentials**
- **Development directory dependencies** (e.g., assuming `target/debug`, `target/release`, or repo root layout)
- **Personal preferences treated as universal defaults**
- **Assumptions about which databases or engines exist** (app must handle zero reference DBs, zero MyWork files, and zero local engines gracefully)
- **Hardcoded hardware assumptions** (e.g., fixed thread counts like `STOCKFISH_THREADS=8`, fixed hash sizes, or assuming GPU/CUDA/DirectML availability — detect CPU cores, RAM, and GPU capabilities dynamically and allow user configuration)

**Backward compatibility:** Generalizing Talon must never break existing user installations or the maintainer's current workspace and data.

---

## 4. Separation of Concerns & Data Boundaries

Maintain a clean, explicit separation between:
1. **Application source code** (`crates/`, `web/`, `docker/`, `scripts/`)
2. **Compiled application resources** (executables, bundled static UI assets, icons)
3. **Release packages** (`dist/` — clean, portable artifacts only)
4. **User-created chess data** (personal PGNs, repertoires, imported databases)
5. **User preferences** (UI layout, theme, engine settings, desktop settings)
6. **Optional engines** (user-supplied Stockfish, Lc0, neural network weights)
7. **Credentials and sensitive data** (API keys, SSH keys, auth tokens — stored separately from portable chess data and never bundled)
8. **Temporary files, caches, and generated indexes** (transposition caches, WebView2 profile data, temporary build files)

**Strict distribution rule:** Never commit or package personal chess preparation, personal databases, credentials, account details, personal settings, private files, or machine-specific configuration into git or release archives.

---

## 5. Updates & Compatibility

- Users must be able to upgrade Talon to a newer version **without losing** their databases, opening preparation, engine configurations, or preferences.
- Keep user data and settings cleanly separated from replaceable application binaries/resources (or use safe, non-destructive upgrade paths).
- Maintain backward compatibility with existing data formats and configurations; when schemas or directory layouts evolve, provide automatic, safe, non-destructive migration paths.

---

## 6. User Experience Principles

Preserve familiar chess database workflows, especially for players coming from ChessBase.

**Prioritize:**
- Fast keyboard navigation and responsive shortcuts
- Clear database management (reference DBs, personal collections, filtering, sorting)
- Every table's columns can be resized and sorted (use `web/columns.js` for new tables)
- Familiar notation, nested variation editing, annotations, and comments
- Easy GUI game/database importing (`.pgn`, `.cbh`, `.2cbh`)
- Simple, reliable saving with unsaved-changes protection
- Clear, predictable local and cloud engine controls
- Minimal setup friction and clear, actionable error messages
- Discoverable advanced functionality (without cluttering basic workflows)

**Avoid:**
- Unnecessary complexity or excessive onboarding wizards
- Mandatory accounts or sign-ins
- Bloated dependencies or heavy frameworks
- Telemetry or phone-home analytics
- Unnecessary background services or resident daemons when Talon is closed

---

## 7. Performance Budgets

Talon's speed and low footprint are defining features. Evaluate every new feature and change against:
1. **Startup latency** — keep cold startup sub-second; avoid blocking work before first paint.
2. **Idle RAM** — keep baseline memory low; lazy-spawn engines (0 MB when off) and unload cleanly when closed.
3. **Idle CPU** — near-0% CPU when not actively analyzing or indexing.
4. **UI responsiveness** — keep rendering, notation editing, and board interaction instantaneous.
5. **Large database scalability** — maintain fast lookups and low memory overhead on 10M+ game databases.
6. **Installation complexity** — keep distribution simple and self-contained.
7. **Long-term maintainability** — favor clean, modular, dependency-light Rust and vanilla web code.

---

## 8. Preventing Feature Bloat & Long-Term Maintainability

As Talon grows, every new feature must preserve the application's lightweight architecture, responsiveness, and long-term maintainability:

1. **Zero-cost when inactive** — optional features must consume negligible CPU and memory when not in use.
2. **Lazy initialization** — load expensive resources and initialize optional functionality only when needed.
3. **No background overhead** — avoid unnecessary startup requests, background polling, persistent timers, and global event listeners.
4. **Bounded caches & clean teardown** — keep all caches bounded and release feature-specific resources when their associated views or boards are closed.
5. **Minimal dependencies** — avoid introducing heavy dependencies unless there is a demonstrated technical need.
6. **Preserve core stack** — keep the existing Rust + native WebView + vanilla JavaScript architecture.
7. **Modular frontend growth** — avoid continually expanding `web/app.js`; implement substantial new features in dedicated modules with clear interfaces and explicit ownership of their state.
8. **Incremental extraction** — gradually extract existing self-contained functionality when working on related features; avoid broad, unrelated rewrites.
9. **Reuse core infrastructure** — reuse existing chess logic, database access, engine management, and saving infrastructure rather than duplicating it.
10. **Async safety** — ensure all new asynchronous operations guard against updating stale boards, positions, databases, or views.
11. **Backward & portable compatibility** — preserve compatibility with existing user data and portable installations.
12. **Targeted regression tests** — add targeted regression tests for important new behavior.
13. **Measure impact** — evaluate significant changes for startup latency, idle RAM, CPU usage, navigation responsiveness, and release size.
14. **Clean primary workspace** — keep advanced functionality discoverable without cluttering the primary chess workspace.

---

## 9. Repository Architecture Overview

| Path | Role |
| --- | --- |
| `crates/chess-cloud-desktop` | Native desktop shell (`Talon.exe`) using `tao` + `wry` (WebView2 on Windows); spawns and manages local bridge lifecycle |
| `crates/chess-cloud-bridge` | Local & cloud HTTP/WebSocket backend (UCI engine manager, `MyWork` PGN workspace, reference DB queries, optional Vast.ai bridge) |
| `crates/chess-cloud-db` | Binary Zobrist reference database engine + `.cbh`/`.2cbh`/`.pgn`/TWIC indexing |
| `crates/chess-cloud-cli` | Command-line utility for DB building, `.cbh` conversion, TWIC updates, and cloud control |
| `crates/chess-cloud-core` | Shared UCI parser, Lc0 contempt profiles, protocol types, and Vast.ai models |
| `web/` | Zero-build frontend UI (`index.html`, `app.js`, `styles.css`, `chess.js`, `study.js`, SVG pieces) |
| `docker/` | Cloud engine container definition |
| `scripts/` | Helper scripts (packaging, batch conversion, testing) |
| `dist/` | Local release staging directory (gitignored) |
| `data/` | Local development user data directory (gitignored; never distribute) |
