# Talon independent regression suite

Run from the project root on Windows with Node 22+, PowerShell, and Rust. Cargo needs the workspace dependencies cached locally. The frontend subset only needs Node.

```powershell
node talon-audit/run.mjs
node talon-audit/run.mjs --frontend
```

On a machine with Codex's bundled Node executable outside PATH, use the launcher. Append -Frontend for the quick checks.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\talon-audit\Run.ps1
```

A passing run exits 0. Test failures and setup errors exit nonzero. Exit 2 indicates Rust files changed during the run. Run again once edits finish. The short source digest covers Rust files in the copied crates. Build warnings about unused provider functions are expected because the suite replaces the provider in its temporary copy.

## What a pass covers

- The actual MyWork results context menu opens the first and fifth game with the correct replacement index and fingerprint. The harness deliberately caches game #1 beforehand.
- Missing identity cannot silently target game #1. An autosave lacking its fingerprint must preserve dirty state.
- A controlled promise pauses Next Game during retrieval. Ordinary navigation works, an intervening edit survives, and a save completing after a tab switch respects a later revision.
- The local bridge replaces the fifth game in a generated PGN. Attempts with a stale or absent fingerprint must return HTTP 409 and preserve the exact bytes.
- A mock UCI process replies to searches but omits bestmove. The engine must recover and deliver fresh analysis. An explicit failed second request followed by a working third request is also accepted.
- A deliberately failed CBH build must preserve a preexisting destination. Multi-CBH jobs currently require explicit rejection. Six simultaneous import requests compete for one writer. Repeated PGN imports with rename must retain both copies.
- A synthetic ledger supplies overdue, future, manual and stopped instances. A fake provider records destruction requests locally and delays one response so a timer extension can be attempted in flight. The future deadline is 10 seconds after setup, with 22 seconds of polling tolerance. The test exercises restart recovery independently of the default rental duration.

## Isolation and limits

The frontend runs selected app.js functions in Node with a minimal DOM, mocked board storage and controlled I/O. UI layout, real WebView events and complete frontend-to-backend integration need separate verification. If functions move, update the fixture bindings and retain the behavioral assertions.

The full run copies only Rust sources and Cargo manifests into a fresh temporary directory, adds the mock engine test there and substitutes cloud destruction and CBH decoding in that copy. It builds offline and starts a loopback-only bridge on a temporary port with a random access token and synthetic workspace. Each run compiles from scratch. No installed engines, real cloud services or personal files are required. The runner removes its temporary build after normal completion.

The CBH fixture opens the real index writer and injects a decoder failure. Conversion fidelity, successful large builds and full-scale performance require separate tests. The cloud checks cover the local lifecycle, not provider billing. Concurrent requests exercise one schedule per run. A green result cannot rule out every race.

## Handoff

Run the suite from a stable working tree. Fix failing behavior in Talon, retain the assertions, run the original project tests separately, and report failures with the source digest. If a supported operation changes intentionally, document the new contract before revising its test.
