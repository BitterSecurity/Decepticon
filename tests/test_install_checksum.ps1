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
