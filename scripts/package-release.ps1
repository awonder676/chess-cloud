<#
.SYNOPSIS
  Build and package a clean, portable Windows x64 release of Talon from an explicit allowlist.

.DESCRIPTION
  Stages only required application executables, web UI assets, documentation, and import scripts
  into dist/Talon-v<Version>-windows-x64/, verifies that no personal chess data, databases,
  credentials, settings, or development artifacts are present, and produces a release .zip archive.

.EXAMPLE
  .\scripts\package-release.ps1
  .\scripts\package-release.ps1 -Version 0.1.0 -SkipBuild
#>
param(
  [string]$Version = "",
  [switch]$SkipBuild,
  # Folder with stockfish.exe and STOCKFISH_LICENSE.txt to include in the package.
  [string]$StockfishDir = "",
  [switch]$NoEngine,
  # Leave out the sample databases, which make-starter.py puts in dist\starter.
  [switch]$NoStarter,
  # Make only the zip, without setup.exe (which needs Inno Setup 7).
  [switch]$NoSetup,
  [switch]$Portable
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

if (-not $Version) {
  $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
  if ($cargoToml -match 'version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
  } else {
    $Version = "0.1.0"
  }
}

if (-not $SkipBuild) {
  Write-Host "Building release binaries..." -ForegroundColor Cyan
  Push-Location $RepoRoot
  try {
    cargo build --release -p chess-cloud-bridge -p chess-cloud-cli
    if ($LASTEXITCODE -ne 0) { throw "Workspace release build failed." }

    Push-Location (Join-Path $RepoRoot "crates\chess-cloud-desktop")
    try {
      cargo build --release
      if ($LASTEXITCODE -ne 0) { throw "Desktop launcher release build failed." }
    } finally {
      Pop-Location
    }
  } finally {
    Pop-Location
  }
}

$desktopExe = Join-Path $RepoRoot "crates\chess-cloud-desktop\target\release\chess-cloud.exe"
$bridgeExe  = Join-Path $RepoRoot "target\release\chess-cloud-bridge.exe"
$cliExe     = Join-Path $RepoRoot "target\release\chess-cloud.exe"

foreach ($reqBin in @($desktopExe, $bridgeExe, $cliExe)) {
  if (-not (Test-Path $reqBin)) {
    throw "Required release binary not found: $reqBin (run without -SkipBuild to compile)."
  }
}

# A program that needs the Visual C++ runtime does not open on PCs without it.
foreach ($bin in @($desktopExe, $bridgeExe, $cliExe)) {
  $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($bin))
  if ($text -match 'VCRUNTIME140|MSVCP140|api-ms-win-crt-') {
    throw "$bin needs Microsoft's Visual C++ runtime ($($Matches[0])). Rebuild without -SkipBuild so .cargo\config.toml applies."
  }
}

$iscc = @("$env:LOCALAPPDATA\Programs", $env:ProgramFiles, ${env:ProgramFiles(x86)}) |
  ForEach-Object { Join-Path $_ "Inno Setup 7\ISCC.exe" } | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $NoSetup -and -not $iscc) {
  throw "Inno Setup 7 is needed to make setup.exe (winget install JRSoftware.InnoSetup.7). Pass -NoSetup to make only the zip."
}

if (-not $StockfishDir) { $StockfishDir = Join-Path $RepoRoot "dist\stockfish" }
if (-not $NoEngine) {
  foreach ($f in @("stockfish.exe", "STOCKFISH_LICENSE.txt")) {
    if (-not (Test-Path (Join-Path $StockfishDir $f))) {
      throw "Missing $f in $StockfishDir. Put it there, pass -StockfishDir, or pass -NoEngine to leave the engine out."
    }
  }
}

$starterDir = Join-Path $RepoRoot "dist\starter"
if (-not $NoStarter -and -not (Test-Path (Join-Path $starterDir "starter-db\meta.json"))) {
  throw "Missing the sample databases in $starterDir. Run scripts\make-starter.py, or pass -NoStarter to leave them out."
}

$pkgName = "Talon-v$Version-windows-x64"
$distDir = Join-Path $RepoRoot "dist"
$stageDir = Join-Path $distDir $pkgName
$zipPath = Join-Path $distDir "$pkgName.zip"

if (Test-Path $stageDir) { Remove-Item $stageDir -Recurse -Force }
if (Test-Path $zipPath)  { Remove-Item $zipPath -Force }

New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir "web\pieces") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir "scripts") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir "data\MyWork") -Force | Out-Null
New-Item -ItemType Directory -Path (Join-Path $stageDir "engines") -Force | Out-Null

# 1. Explicit Allowlist: Executables
Copy-Item $desktopExe (Join-Path $stageDir "Talon.exe")
Copy-Item $bridgeExe  (Join-Path $stageDir "chess-cloud-bridge.exe")
Copy-Item $cliExe     (Join-Path $stageDir "chess-cloud-cli.exe")

# 2. Explicit Allowlist: Web UI Static Assets
$webAllowlist = @(
  "index.html",
  "app.js",
  "live.js",
  "rentals.js",
  "gameinfo.js",
  "library.js",
  "databases.js",
  "columns.js",
  "newtoyou.js",
  "newtoyou.css",
  "menu.js",
  "places.js",
  "motion.js",
  "narrow.js",
  "rows.js",
  "sync.js",
  "twic.js",
  "styles.css",
  "chess.js",
  "study.js",
  "engines.js",
  "dossier.js",
  "dossier-play.js",
  "expected.bin",
  "dossier.css",
  "icon.svg",
  "logo.png",
  "pieces.svg",
  "talon.ico"
)
foreach ($f in $webAllowlist) {
  $src = Join-Path $RepoRoot "web\$f"
  if (-not (Test-Path $src)) { throw "Required web asset missing: $src" }
  Copy-Item $src (Join-Path $stageDir "web\$f")
}
# Every file index.html loads must be staged, or the packaged app cannot start.
$indexHtml = Get-Content (Join-Path $RepoRoot "web\index.html") -Raw
foreach ($m in [regex]::Matches($indexHtml, '(?:src|href)\s*=\s*["'']?/([^"''\s>?#]+)')) {
  $ref = $m.Groups[1].Value
  if (-not (Test-Path (Join-Path $stageDir "web\$ref"))) {
    throw "web/index.html loads '$ref', but it is not in the release allowlist."
  }
}
$pieceFiles = Get-ChildItem (Join-Path $RepoRoot "web\pieces") -Filter "*.svg" -File
if ($pieceFiles.Count -lt 12) {
  throw "Expected 12 piece SVGs in web/pieces, found $($pieceFiles.Count)."
}
foreach ($pf in $pieceFiles) {
  Copy-Item $pf.FullName (Join-Path $stageDir "web\pieces\$($pf.Name)")
}

# 3. Explicit Allowlist: Documentation & Import Utilities
foreach ($doc in @("README.md", "GUIDE.md", "LICENSE")) {
  $src = Join-Path $RepoRoot $doc
  if (Test-Path $src) {
    Copy-Item $src (Join-Path $stageDir $doc)
  }
}
Copy-Item (Join-Path $RepoRoot "scripts\convert-cbh-folder.ps1") (Join-Path $stageDir "scripts\convert-cbh-folder.ps1")

# 4. Sanitized Starter Placeholders
Set-Content -Path (Join-Path $stageDir "data\MyWork\PUT_YOUR_PGNS_HERE.txt") -Encoding UTF8 -Value @(
  "Place your personal .pgn repertoire or game files in this folder (or create new ones inside Talon)."
  "To convert existing ChessBase .cbh/.2cbh databases, see GUIDE.md."
)
if ($NoEngine) {
  Set-Content -Path (Join-Path $stageDir "engines\PUT_STOCKFISH_HERE.txt") -Encoding UTF8 -Value @(
    "Optional: Place stockfish.exe (and/or lc0.exe + .pb.gz weights) in this folder for local engine analysis."
    "Talon detects engines here automatically on launch."
  )
} else {
  Copy-Item (Join-Path $StockfishDir "stockfish.exe") (Join-Path $stageDir "engines\stockfish.exe")
  Copy-Item (Join-Path $StockfishDir "STOCKFISH_LICENSE.txt") (Join-Path $stageDir "engines\STOCKFISH_LICENSE.txt")
  Set-Content -Path (Join-Path $stageDir "engines\README.txt") -Encoding UTF8 -Value @(
    "Stockfish is included and used automatically when you turn on analysis."
    "Source and license: https://github.com/official-stockfish/Stockfish (GNU GPLv3, see STOCKFISH_LICENSE.txt)."
    "To use another version, replace stockfish.exe. For Lc0, put lc0.exe and its .pb.gz weights here."
  )
}
if ($Portable) {
  Set-Content -Path (Join-Path $stageDir "portable.txt") -Encoding UTF8 -Value "Portable mode enabled: Talon stores data and WebView cache inside ./data."
}

# 5. Automated Hygiene Verification
Write-Host "Verifying staged release hygiene..." -ForegroundColor Cyan
$forbiddenExtensions = @(
  ".pgn", ".cbh", ".2cbh", ".cbg", ".cbp", ".cbt", ".cba", ".cbv",
  ".cbj", ".cbc", ".cbs", ".cbl", ".cbo", ".cbm", ".cbf",
  ".bin", ".idx", ".dir", ".post", ".raw",
  ".pdb", ".log", ".tmp", ".pem", ".key", ".pb.gz", ".nnue"
)
$forbiddenNames = @(
  ".vast_api_key", ".lichess_account", "vast_lifecycle.json", ".env", ".env.local", "desktop_settings.json",
  "meta.json", "id_rsa", "id_ed25519"
)
$forbiddenDirs = @(".git", "target", "node_modules")

$violations = @()
Get-ChildItem -Path $stageDir -Recurse -Force | ForEach-Object {
  $rel = $_.FullName.Substring($stageDir.Length).TrimStart('\')
  if ($_.PSIsContainer) {
    if ($forbiddenDirs -contains $_.Name.ToLowerInvariant()) {
      $violations += "Forbidden directory: $rel"
    }
  } else {
    $lowerName = $_.Name.ToLowerInvariant()
    $lowerExt  = $_.Extension.ToLowerInvariant()
    if ($forbiddenNames -contains $lowerName) {
      $violations += "Forbidden file: $rel"
    }
    foreach ($ext in $forbiddenExtensions) {
      if ($lowerName.EndsWith($ext)) {
        $violations += "Forbidden extension ($ext): $rel"
        break
      }
    }
  }
}

if ($violations.Count -gt 0) {
  Remove-Item $stageDir -Recurse -Force
  throw "Release hygiene check FAILED:`n - " + ($violations -join "`n - ")
}

# The samples are databases, so they are added after the check above, by exact name. Talon copies
# them into a brand-new library. They must not be in data, or unzipping an update would replace
# files in the user's own library.
if (-not $NoStarter) {
  $stageStarter = Join-Path $stageDir "starter"
  New-Item -ItemType Directory -Path "$stageStarter\MyWork", "$stageStarter\starter-db\dedup.bin" -Force | Out-Null
  $starterFiles = @("SOURCES.txt", "starter-db\dedup.bin\README.txt", "MyWork\Sample Database.pgn", "MyWork\My Games.pgn", "MyWork\OnlineGames.pgn") +
    (Get-ChildItem (Join-Path $starterDir "starter-db") -File |
      Where-Object { $_.Name -match '^(meta\.json|(games|moves|strings|fingerprints)\.(bin|idx)|big-\d+\.(one|dir|post)|recent[\w-]*\.(one|dir|post))$' } |
      ForEach-Object { "starter-db\$($_.Name)" })
  foreach ($f in $starterFiles) { Copy-Item (Join-Path $starterDir $f) (Join-Path $stageStarter $f) -ErrorAction Stop }
}

# 6. Create Release Zip Archive
Write-Host "Creating $zipPath ..." -ForegroundColor Cyan
Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -CompressionLevel Optimal

$zipSizeMb = [Math]::Round((Get-Item $zipPath).Length / 1MB, 2)
Write-Host "Release package created and verified: $zipPath ($zipSizeMb MB)" -ForegroundColor Green

# 7. Create setup.exe from the same files
if (-not $NoSetup) {
  $setupName = "$pkgName-setup"
  & $iscc /Qp "/DVersion=$Version" "/DSource=$stageDir" "/DOutDir=$distDir" "/DOutName=$setupName" (Join-Path $PSScriptRoot "setup.iss")
  if ($LASTEXITCODE -ne 0) { throw "Making setup.exe failed." }
  Write-Host "Setup created: $(Join-Path $distDir "$setupName.exe")" -ForegroundColor Green
}
