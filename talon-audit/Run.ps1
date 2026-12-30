param([switch]$Frontend)
$ErrorActionPreference = 'Stop'
$runtime = Get-Command node.exe -ErrorAction SilentlyContinue
if ($runtime) {
    $exe = $runtime.Source
} else {
    $bin = Join-Path $env:USERPROFILE 'AppData\Local\OpenAI\Codex\bin'
    $exe = Get-ChildItem -Path "$bin\*\node.exe" -File -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}
if (-not $exe) { throw 'Install Node.js 22 or later, or run node talon-audit/run.mjs with an existing Node runtime.' }
$runner = Join-Path $PSScriptRoot 'run.mjs'
if ($Frontend) {
    & $exe $runner --frontend
} else {
    & $exe $runner
}
exit $LASTEXITCODE
