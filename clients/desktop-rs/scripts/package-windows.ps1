param(
    [string]$OutDir,
    [string]$TargetDir,
    [switch]$Check
)

$ErrorActionPreference = 'Stop'
$workspace = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$repository = (Resolve-Path (Join-Path (Join-Path $workspace '..') '..')).Path
$serverManifest = Join-Path (Join-Path (Join-Path $repository 'runtime') 'quantum-agent') 'Cargo.toml'
$uiManifest = Join-Path $workspace 'Cargo.toml'
$lockFile = Join-Path $workspace 'Cargo.lock'
$readme = Join-Path $workspace 'README.md'
if ([string]::IsNullOrWhiteSpace($OutDir)) { $OutDir = Join-Path $workspace 'dist' }
if ([string]::IsNullOrWhiteSpace($TargetDir)) { $TargetDir = Join-Path $workspace 'target' }

if (!(Test-Path -LiteralPath $serverManifest -PathType Leaf)) { throw "work_server manifest is missing: $serverManifest" }
if (!(Test-Path -LiteralPath $uiManifest -PathType Leaf)) { throw "Desktop workspace manifest is missing: $uiManifest" }
if (!(Test-Path -LiteralPath $lockFile -PathType Leaf)) { throw "Desktop workspace lockfile is missing: $lockFile" }
if (!(Test-Path -LiteralPath $readme -PathType Leaf)) { throw "Desktop README is missing: $readme" }
if (!(Test-Path -LiteralPath (Join-Path $repository 'LICENSE') -PathType Leaf)) { throw 'Repository LICENSE is missing.' }
if (!(Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'cargo is required to package the desktop app.' }
if (!(Get-Command Compress-Archive -ErrorAction SilentlyContinue)) { throw 'Compress-Archive is required to create the Windows archive.' }

if ($Check) {
    $releaseDir = Join-Path $TargetDir 'release'
    $serverOutput = Join-Path $releaseDir 'work_server.exe'
    $desktopOutput = Join-Path $releaseDir 'decepticon-ui.exe'
    $resourceOutput = Join-Path (Join-Path $OutDir 'decepticon-desktop-windows-x64') 'resources/work_server.exe'
    $platform = [Environment]::OSVersion.Platform
    if ($platform -eq [PlatformID]::Win32NT) {
        Write-Output "Windows package paths and tools are valid; expected server: $serverOutput; expected UI: $desktopOutput; embedded server: $resourceOutput"
    } else {
        Write-Output "Windows package paths and shared tools are valid under $($PSVersionTable.PSEdition); expected server: $serverOutput; expected UI: $desktopOutput; embedded server: $resourceOutput; native Windows build checks are unavailable on this host."
    }
    return
}

if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'This package script requires Windows. Use -Check for path validation.'
}

$previousTargetDir = $env:CARGO_TARGET_DIR
$scratch = Join-Path $env:TEMP "decepticon-desktop-rs-$([IO.Path]::GetRandomFileName())"
New-Item -ItemType Directory -Path $scratch -Force | Out-Null

try {
    $env:CARGO_TARGET_DIR = $TargetDir
    & cargo build --locked --release --manifest-path $serverManifest --bin work_server
    if ($LASTEXITCODE -ne 0) { throw "work_server build failed: $LASTEXITCODE" }
    & cargo build --locked --release --manifest-path $uiManifest -p decepticon-ui
    if ($LASTEXITCODE -ne 0) { throw "decepticon-ui build failed: $LASTEXITCODE" }

    $server = Join-Path $TargetDir 'release\work_server.exe'
    $desktop = Join-Path $TargetDir 'release\decepticon-ui.exe'
    if (!(Test-Path -LiteralPath $server -PathType Leaf)) { throw "Built work_server is missing: $server" }
    if (!(Test-Path -LiteralPath $desktop -PathType Leaf)) { throw "Built decepticon-ui is missing: $desktop" }

    $package = Join-Path $scratch 'decepticon-desktop-windows-x64'
    $resources = Join-Path $package 'resources'
    New-Item -ItemType Directory -Path $resources -Force | Out-Null
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    Copy-Item -LiteralPath $desktop -Destination (Join-Path $package 'decepticon-ui.exe')
    Copy-Item -LiteralPath $server -Destination (Join-Path $resources 'work_server.exe')
    Copy-Item -LiteralPath (Join-Path $repository 'LICENSE') -Destination (Join-Path $package 'LICENSE')
    Copy-Item -LiteralPath $readme -Destination (Join-Path $package 'README.md')

    $archive = Join-Path (Resolve-Path $OutDir).Path 'decepticon-desktop-windows-x64.zip'
    Compress-Archive -Path (Join-Path $package '*') -DestinationPath $archive -Force
    Write-Output $archive
} finally {
    $env:CARGO_TARGET_DIR = $previousTargetDir
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
