param(
    [switch]$Preview,
    [string]$TargetDir = (Join-Path $env:LOCALAPPDATA 'decepticon-quantum-target')
)

$ErrorActionPreference = 'Stop'
$repository = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$target = 'x86_64-pc-windows-msvc'
$previousTargetDir = $env:CARGO_TARGET_DIR
$node = (Get-Command node.exe -ErrorAction Stop).Source
$npm = Join-Path (Split-Path $node -Parent) 'node_modules\npm\bin\npm-cli.js'
if (!(Test-Path -LiteralPath $npm -PathType Leaf)) {
    throw 'The Node.js installation must include npm-cli.js next to node.exe.'
}
$compiler = & rustc -vV
if ($LASTEXITCODE -ne 0 -or $compiler -notcontains "host: $target") {
    throw 'This package requires a native Windows x64 MSVC Rust toolchain.'
}

$scratch = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP "decepticon-package-$([IO.Path]::GetRandomFileName())") -Force).FullName
Push-Location $repository
try {
    $env:CARGO_TARGET_DIR = $TargetDir
    # The target is shared with other task worktrees. Force Cargo to rebuild this worktree's local crate.
    Get-ChildItem (Join-Path $repository 'runtime\quantum-agent\src') -Recurse -File -Filter '*.rs' |
        ForEach-Object { $_.LastWriteTimeUtc = [DateTime]::UtcNow }
    $arguments = @('build', '--locked', '--manifest-path', 'runtime/quantum-agent/Cargo.toml', '--bin', 'work_server')
    if (!$Preview) { $arguments += '--release' }
    & cargo @arguments
    if ($LASTEXITCODE -ne 0) { throw "work_server build failed: $LASTEXITCODE" }

    $profile = if ($Preview) { 'debug' } else { 'release' }
    $builtServer = Join-Path $TargetDir "$profile\work_server.exe"
    if (!(Test-Path -LiteralPath $builtServer -PathType Leaf)) { throw 'Built work_server.exe is missing.' }
    $serverCopy = Join-Path $scratch 'work_server.exe'
    Copy-Item -LiteralPath $builtServer -Destination $serverCopy
    $overlay = Join-Path $scratch 'resources.json'
    $config = @{ build = @{ beforeBuildCommand = '' }; bundle = @{ resources = @{ $serverCopy = 'work_server.exe' } } } | ConvertTo-Json -Depth 5
    [IO.File]::WriteAllText($overlay, $config)

    $tauri = Join-Path $repository 'node_modules\@tauri-apps\cli\tauri.js'
    if (!(Test-Path -LiteralPath $tauri -PathType Leaf)) {
        & $node $npm ci --ignore-scripts
        if ($LASTEXITCODE -ne 0) { throw "npm ci failed: $LASTEXITCODE" }
    }
    Push-Location (Join-Path $repository 'clients\desktop')
    try {
        Get-ChildItem (Join-Path $repository 'clients\desktop\src-tauri\src') -Recurse -File -Filter '*.rs' |
            ForEach-Object { $_.LastWriteTimeUtc = [DateTime]::UtcNow }
        & $node (Join-Path $repository 'node_modules\typescript\bin\tsc') --noEmit
        if ($LASTEXITCODE -ne 0) { throw "TypeScript check failed: $LASTEXITCODE" }
        & $node (Join-Path $repository 'node_modules\vite\bin\vite.js') build
        if ($LASTEXITCODE -ne 0) { throw "Vite build failed: $LASTEXITCODE" }
        $arguments = @('build', '--bundles', 'nsis', '--config', $overlay)
        if ($Preview) { $arguments += '--debug' }
        $arguments += @('--', '--locked')
        & $node $tauri @arguments
    } finally { Pop-Location }
    if ($LASTEXITCODE -ne 0) { throw "Tauri NSIS build failed: $LASTEXITCODE" }
    Write-Output (Join-Path $TargetDir "$profile\bundle\nsis")
} finally {
    $env:CARGO_TARGET_DIR = $previousTargetDir
    Pop-Location
    Remove-Item -LiteralPath $scratch -Recurse -Force
}
