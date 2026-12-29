<#
.SYNOPSIS
  Batch-convert a folder of ChessBase .cbh / .2cbh databases into annotated .pgn files for Talon's data/MyWork/.

.EXAMPLE
  .\scripts\convert-cbh-folder.ps1 -SourceDir "C:\Users\you\Documents\ChessBase\MyWork" -DestDir "data\MyWork"
#>
param(
  [Parameter(Mandatory = $true)]
  [string]$SourceDir,

  [string]$DestDir = "data\MyWork",

  [string]$CliPath = ""
)

$ErrorActionPreference = "Stop"

if (-not $CliPath) {
  foreach ($cand in @(".\chess-cloud-cli.exe", ".\target\release\chess-cloud-cli.exe", ".\target\debug\chess-cloud-cli.exe")) {
    if (Test-Path $cand) { $CliPath = (Resolve-Path $cand).Path; break }
  }
}
if (-not $CliPath -or -not (Test-Path $CliPath)) {
  throw "chess-cloud-cli.exe not found. Build it with: cargo build --release -p chess-cloud-cli"
}

$srcRoot = (Resolve-Path $SourceDir).Path.TrimEnd('\')
New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
$dstRoot = (Resolve-Path $DestDir).Path.TrimEnd('\')

$files = Get-ChildItem -Path $srcRoot -Recurse -File | Where-Object { $_.Extension -in ".cbh", ".2cbh" }
Write-Host "Found $($files.Count) ChessBase database(s) in $srcRoot" -ForegroundColor Cyan

$ok = 0
$fail = 0
foreach ($f in $files) {
  $rel = $f.FullName.Substring($srcRoot.Length).TrimStart('\')
  $outRel = [IO.Path]::ChangeExtension($rel, ".pgn")
  $outPath = Join-Path $dstRoot $outRel
  $outParent = Split-Path $outPath -Parent
  New-Item -ItemType Directory -Path $outParent -Force | Out-Null

  Write-Host "  Converting $rel -> $outRel ..." -NoNewline
  & $CliPath db cbh-to-pgn $f.FullName $outPath
  if ($LASTEXITCODE -eq 0) {
    Write-Host " OK" -ForegroundColor Green
    $ok++
  } else {
    Write-Host " FAILED" -ForegroundColor Red
    $fail++
  }
}

Write-Host "`nDone! Converted $ok database(s) ($fail failed) into $dstRoot" -ForegroundColor Cyan
