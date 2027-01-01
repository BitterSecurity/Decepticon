$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$source = [regex]::Replace([IO.File]::ReadAllText($installer), '(?m)^Main\s*$', '')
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

# No downloads or native binaries. Exercise the real file commit with synthetic bytes.
$fixture = Join-Path $env:TEMP ('prior-' + [guid]::NewGuid().ToString('N'))
$bin = Join-Path $fixture 'bin'
$marker = Join-Path $fixture '.version'
$binary = Join-Path $bin 'decepticon.exe'
$priorSkip = $env:DECEPTICON_SKIP_VERIFY
$env:DECEPTICON_SKIP_VERIFY = '0'
function Invoke-WebRequest {
    param($Uri, $OutFile)
    if ($Uri.EndsWith('/checksums.txt')) {
        [IO.File]::WriteAllText($OutFile, 'partial')
        if ($script:failure -eq 'download') { throw 'synthetic private detail' }
        if ($script:failure -eq 'read') { [IO.File]::Delete($OutFile); return }
        $digest = Get-Sha256 $script:candidate
        if ($script:failure -eq 'mismatch') { $digest = '0' * 64 }
        [IO.File]::WriteAllText($OutFile, "$digest  decepticon-windows-amd64.exe")
    } else {
        $script:candidate = $OutFile
        [IO.File]::WriteAllText($OutFile, 'candidate')
        if ($script:failure -eq 'binary') { throw 'partial download' }
    }
}
try {
    [IO.Directory]::CreateDirectory($bin) | Out-Null
    [IO.File]::WriteAllText($binary, 'old')
    [IO.File]::WriteAllText($marker, 'previous')
    foreach ($case in @('binary', 'download', 'read', 'mismatch', 'marker')) {
        $script:failure = $case
        if ($case -eq 'marker') {
            [IO.File]::Delete($marker)
            [IO.Directory]::CreateDirectory($marker) | Out-Null
        }
        $failureMessage = ''
        try { Install-LauncherBinary 'test' 'amd64' $fixture $bin }
        catch { $failureMessage = $_.Exception.Message }
        if ($failureMessage -notlike 'Failed to *' -or $failureMessage -like '*private detail*') {
            throw "Unexpected diagnostic for $case"
        }
        if ([IO.File]::ReadAllText($binary) -ne 'old') { throw "Prior launcher lost on $case" }
        if ($case -eq 'marker') {
            [IO.Directory]::Delete($marker)
            [IO.File]::WriteAllText($marker, 'previous')
        }
        if ([IO.File]::ReadAllText($marker) -ne 'previous') { throw "Prior version lost on $case" }
        if (@(Get-ChildItem -LiteralPath $fixture -Force -Recurse -File).Count -ne 2) { throw 'Unexpected temporary file' }
    }
    $script:failure = ''
    Install-LauncherBinary 'test' 'amd64' $fixture $bin
    if ([IO.File]::ReadAllText($binary) -ne 'candidate' -or [IO.File]::ReadAllText($marker).Trim() -ne 'test') {
        throw 'Verified replacement failed'
    }
} finally {
    $env:DECEPTICON_SKIP_VERIFY = $priorSkip
    Remove-Item -LiteralPath $fixture -Recurse -Force
}
