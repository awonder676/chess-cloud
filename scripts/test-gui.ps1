param(
    [int]$Port = 8787,
    [string]$DbDir = "data\db",
    [switch]$NoBrowser,
    [switch]$NoEngines
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

# Clean up any leftover local bridge holding the port
Stop-Process -Name chess-cloud-bridge -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 300

# Ensure Rust's cargo/rustc are on PATH in this session
if (Test-Path "$env:USERPROFILE\.cargo\bin") {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
}

$env:BRIDGE_BIND = "127.0.0.1:$Port"
$env:WEB_DIR = Join-Path $RepoRoot "web"
$env:AUTO_SHUTDOWN_MINUTES = "0"

# Auto-detect local Windows Stockfish + Lc0 (DirectML GPU) unless -NoEngines is passed
if (-not $NoEngines) {
    if (-not $env:STOCKFISH_BIN) {
        $sfCandidates = @(
            "$env:USERPROFILE\Downloads\stockfish-windows-x86-64-avx2\stockfish\stockfish-windows-x86-64-avx2.exe",
            "$env:USERPROFILE\Downloads\stockfish-windows-x86-64-universal\stockfish\stockfish-windows-x86-64-universal.exe",
            "$env:USERPROFILE\Downloads\Toby-light-2026-11-13\Toby\stockfish\stockfish.exe"
        )
        foreach ($c in $sfCandidates) {
            if (Test-Path $c) {
                $env:STOCKFISH_BIN = $c
                if (-not $env:STOCKFISH_THREADS) {
                    # Use half of logical cores locally so Stockfish + Lc0 + browser run smoothly together
                    $env:STOCKFISH_THREADS = [string][Math]::Max(2, [int]([Environment]::ProcessorCount / 2))
                }
                if (-not $env:STOCKFISH_HASH_MB) {
                    $env:STOCKFISH_HASH_MB = "512"
                }
                Write-Host "Local Stockfish ($($env:STOCKFISH_THREADS) threads, $($env:STOCKFISH_HASH_MB)MB hash): $c" -ForegroundColor Green
                break
            }
        }
    }
    if (-not $env:LC0_BIN) {
        $lc0Dir = "$env:USERPROFILE\Downloads\lc0-v0.32.0-windows-onnx-dml"
        $lc0Exe = Join-Path $lc0Dir "lc0.exe"
        $lc0Weights = Join-Path $lc0Dir "791556.pb.gz"
        if ((Test-Path $lc0Exe) -and (Test-Path $lc0Weights)) {
            $env:LC0_BIN = $lc0Exe
            $env:LC0_WEIGHTS = $lc0Weights
            $env:LC0_BACKEND = "onnx-dml"
            Write-Host "Local Lc0 (ONNX-DML): $lc0Exe" -ForegroundColor Green
        }
    }
}

$FullDbDir = Join-Path $RepoRoot $DbDir
if (Test-Path (Join-Path $FullDbDir "meta.json")) {
    $env:CHESS_CLOUD_DB_DIR = $FullDbDir
    Write-Host "Attaching local database index: $FullDbDir" -ForegroundColor Green
} else {
    Write-Host "No local DB index at $FullDbDir yet (starter book fallback active)." -ForegroundColor Yellow
}

$Url = "http://127.0.0.1:$Port"
Write-Host "Starting chess-cloud Web UI at $Url (press Ctrl+C to stop)..." -ForegroundColor Cyan

if (-not $NoBrowser) {
    Start-Job -ScriptBlock {
        param($u)
        Start-Sleep -Seconds 2
        Start-Process $u
    } -ArgumentList $Url | Out-Null
}

$ReleaseExe = Join-Path $RepoRoot "target\release\chess-cloud-bridge.exe"
$DebugExe = Join-Path $RepoRoot "target\debug\chess-cloud-bridge.exe"
if ((Test-Path $DebugExe) -and ((-not (Test-Path $ReleaseExe)) -or ((Get-Item $DebugExe).LastWriteTime -gt (Get-Item $ReleaseExe).LastWriteTime))) {
    & $DebugExe
} elseif (Test-Path $ReleaseExe) {
    & $ReleaseExe
} else {
    cargo run --bin chess-cloud-bridge
}
