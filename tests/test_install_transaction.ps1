$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$source = [IO.File]::ReadAllText($installer)
$source = [regex]::Replace($source, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($source))

# The sibling matches the wildcard pattern and must never be hashed instead.
$root = Join-Path $env:TEMP ('checksum-' + [guid]::NewGuid().ToString('N'))
try {
    foreach ($name in @('[QA]', 'Q')) {
        $dir = Join-Path $root $name
        [IO.Directory]::CreateDirectory($dir) | Out-Null
        [IO.File]::WriteAllText((Join-Path $dir 'fixture'), $name)
    }
    $path = Join-Path (Join-Path $root '[QA]') 'fixture'
    $expected = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
    if ((Get-Sha256 $path) -ne $expected) { throw 'Hash came from a different path' }
} finally {
    Remove-Item -LiteralPath $root -Force -Recurse
}

$fixture = Join-Path $env:TEMP ('decepticon-install-test-' + [guid]::NewGuid().ToString('N'))
$bin = Join-Path $fixture 'bin'
New-Item -ItemType Directory -Force -Path $bin | Out-Null
$binary = Join-Path $bin 'decepticon.exe'
$marker = Join-Path $fixture '.version'
[IO.File]::WriteAllText($binary, 'old-binary')
[IO.File]::WriteAllText($marker, '2.2.2')
$blocked = $false
try { Assert-CompatibleHome '3.0.0' $fixture } catch { $blocked = $true }
if (-not $blocked) { throw 'v3 installer accepted a v2 home' }
Assert-CompatibleHome '2.2.3' $fixture
$priorSkip = $env:DECEPTICON_SKIP_VERIFY
$env:DECEPTICON_SKIP_VERIFY = '1'
$script:failDownload = $true
function Invoke-WebRequest {
    param($Uri, $OutFile)
    [IO.File]::WriteAllText($OutFile, 'candidate-binary')
    if ($script:failDownload) { throw 'injected download failure' }
}
function Assert-Prior {
    if ([IO.File]::ReadAllText($binary) -ne 'old-binary') { throw 'prior binary changed' }
    if ([IO.File]::ReadAllText($marker) -ne '2.2.2') { throw 'prior marker changed' }
    if (@(Get-ChildItem $bin -Filter '.decepticon.download.*').Count -ne 0) { throw 'staged binary leaked' }
    if (@(Get-ChildItem $bin -Filter '.decepticon.backup.*').Count -ne 0) { throw 'backup binary leaked' }
    if (@(Get-ChildItem $fixture -Filter '.version.tmp.*').Count -ne 0) { throw 'staged marker leaked' }
    if (@(Get-ChildItem $fixture -Filter '.checksums.tmp.*').Count -ne 0) { throw 'staged checksum leaked' }
}
try {
    $failed = $false
    try { Install-LauncherBinary '3.0.0-rc' 'amd64' $fixture $bin } catch { $failed = $true }
    if (-not $failed) { throw 'download failure was accepted' }
    Assert-Prior

    $script:failDownload = $false
    $env:DECEPTICON_SKIP_VERIFY = '0'
    function Assert-AssetSignature { }
    function Assert-Sha256 { throw 'injected checksum mismatch' }
    $failed = $false
    try { Install-LauncherBinary '3.0.0-rc' 'amd64' $fixture $bin } catch { $failed = $true }
    if (-not $failed) { throw 'checksum failure was accepted' }
    Assert-Prior
    $env:DECEPTICON_SKIP_VERIFY = '1'

    Remove-Item -LiteralPath $marker -Force
    New-Item -ItemType Directory -Path $marker | Out-Null
    $failed = $false
    try { Install-LauncherBinary '3.0.0-rc' 'amd64' $fixture $bin } catch { $failed = $true }
    if (-not $failed) { throw 'marker replacement failure was accepted' }
    if ([IO.File]::ReadAllText($binary) -ne 'old-binary') { throw 'prior binary not restored' }
    if (-not (Test-Path -LiteralPath $marker -PathType Container)) { throw 'prior marker path changed' }
    Remove-Item -LiteralPath $marker -Force
    [IO.File]::WriteAllText($marker, '2.2.2')
    Install-LauncherBinary '3.0.0-rc' 'amd64' $fixture $bin
    if ([IO.File]::ReadAllText($binary) -ne 'candidate-binary') { throw 'candidate binary not committed' }
    if (([IO.File]::ReadAllText($marker)).Trim() -ne '3.0.0-rc') { throw 'candidate version not committed' }
    Remove-Item -LiteralPath $binary
    New-Item -ItemType Directory -Path $binary | Out-Null
    [IO.File]::WriteAllText((Join-Path $binary 'user-file'), 'keep')
    $failed = $false
    try { Install-LauncherBinary '3.0.0-rc' 'amd64' $fixture $bin } catch { $failed = $true }
    if (-not $failed) { throw 'directory at launcher path was accepted' }
    if ([IO.File]::ReadAllText((Join-Path $binary 'user-file')) -ne 'keep') { throw 'directory data changed' }
    if (([IO.File]::ReadAllText($marker)).Trim() -ne '3.0.0-rc') { throw 'marker changed for invalid path' }
    Write-Host 'PASS: Windows installer preserves prior binary and marker across download, checksum and commit failures; refuses a directory at launcher path'
} finally {
    $env:DECEPTICON_SKIP_VERIFY = $priorSkip
    Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue
}
