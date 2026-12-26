# Build work_server and run the desktop shell with DECEPTICON_DESKTOP_WORK_SERVER set.
param(
    [string]$TargetDir = $(if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $env:LOCALAPPDATA 'decepticon-quantum-target' })
)

$ErrorActionPreference = 'Stop'
$repository = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$node = (Get-Command node.exe -ErrorAction Stop).Source
$npm = Join-Path (Split-Path $node -Parent) 'node_modules\npm\bin\npm-cli.js'

Push-Location $repository
$previousTarget = $env:CARGO_TARGET_DIR
try {
    $env:CARGO_TARGET_DIR = $TargetDir
    Get-ChildItem (Join-Path $repository 'runtime\quantum-agent\src') -Recurse -File -Filter '*.rs' |
        ForEach-Object { $_.LastWriteTimeUtc = [DateTime]::UtcNow }
    & cargo build --locked --manifest-path runtime/quantum-agent/Cargo.toml --bin work_server
    if ($LASTEXITCODE -ne 0) { throw "work_server build failed: $LASTEXITCODE" }
    $server = Join-Path $TargetDir 'debug\work_server.exe'
    if (!(Test-Path -LiteralPath $server -PathType Leaf)) { throw "Missing $server" }
    $env:DECEPTICON_DESKTOP_WORK_SERVER = (Resolve-Path -LiteralPath $server).Path
    Write-Host "DECEPTICON_DESKTOP_WORK_SERVER=$($env:DECEPTICON_DESKTOP_WORK_SERVER)"
    Push-Location (Join-Path $repository 'clients\desktop')
    try {
        $tauri = Join-Path $repository 'node_modules\@tauri-apps\cli\tauri.js'
        if (!(Test-Path -LiteralPath $tauri -PathType Leaf)) {
            & $node $npm ci --ignore-scripts --no-audit --no-fund
            if ($LASTEXITCODE -ne 0) { throw "npm ci failed: $LASTEXITCODE" }
            $tauri = Join-Path $repository 'node_modules\@tauri-apps\cli\tauri.js'
        }
        & $node $tauri dev
        if ($LASTEXITCODE -ne 0) { throw "tauri dev failed: $LASTEXITCODE" }
    } finally { Pop-Location }
} finally {
    $env:CARGO_TARGET_DIR = $previousTarget
    Pop-Location
}