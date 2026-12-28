$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$source = [IO.File]::ReadAllText($installer)
$source = [regex]::Replace($source, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($source))

$priorSkip = $env:DECEPTICON_SKIP_VERIFY
$env:DECEPTICON_SKIP_VERIFY = '0'
$hostExe = if ($PSVersionTable.PSEdition -eq 'Core') { Join-Path $PSHOME 'pwsh.exe' } else { Join-Path $PSHOME 'powershell.exe' }
$escapedInstaller = $installer.Replace("'", "''")
$fixture = $null

function New-Fixture {
    $root = Join-Path $env:TEMP ('decepticon-install-verify-' + [guid]::NewGuid().ToString('N'))
    $bin = Join-Path $root 'bin'
    New-Item -ItemType Directory -Force -Path $bin | Out-Null
    [IO.File]::WriteAllText((Join-Path $bin 'decepticon.exe'), 'old-binary')
    [IO.File]::WriteAllText((Join-Path $root '.version'), '2.1.0')
    return $root
}

function Assert-PriorPreserved {
    param([string]$Root)
    if ([IO.File]::ReadAllText((Join-Path $Root 'bin\decepticon.exe')) -ne 'old-binary') { throw 'prior launcher changed' }
    if (([IO.File]::ReadAllText((Join-Path $Root '.version'))).Trim() -ne '2.1.0') { throw 'prior version marker changed' }
    if (@(Get-ChildItem (Join-Path $Root 'bin') -Filter '.*').Count -ne 0) { throw 'staging file leaked' }
}

function Invoke-HarnessCase {
    param([string]$Body)
    $root = New-Fixture
    $bin = Join-Path $root 'bin'
    $harness = Join-Path $root 'harness.ps1'
    $text = @'
$ErrorActionPreference = 'Stop'
$source = [IO.File]::ReadAllText('__INSTALLER__')
$source = [regex]::Replace($source, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($source))
$env:DECEPTICON_SKIP_VERIFY = '0'
function Write-Err { param($m) Write-Host "ERR: $m" }
function Write-Warn { param($m) Write-Host "WARN: $m" }
function Write-Info { param($m) Write-Host "INFO: $m" }
function Write-Success { param($m) Write-Host "OK: $m" }
function Assert-AssetSignature { param($Name, $Path, $Version) }
'@
    $text = $text.Replace('__INSTALLER__', $escapedInstaller)
    $text += "`n" + $Body + "`ntry {`n    Install-LauncherBinary '2.2.2' 'amd64' '$($root.Replace("'", "''"))' '$($bin.Replace("'", "''"))'`n} catch {`n    Write-Err `$_.Exception.Message`n    exit 1`n}`n"
    [IO.File]::WriteAllText($harness, $text)
    $output = & $hostExe -NoProfile -ExecutionPolicy Bypass -File $harness 2>&1 | Out-String
    return [pscustomobject]@{ Root = $root; Output = $output; ExitCode = $LASTEXITCODE }
}

try {
    # Manifest parsing tolerates blank, short and unrelated lines under StrictMode.
    $root = New-Fixture
    $bin = Join-Path $root 'bin'
    $candidate = Join-Path $root 'candidate-src'
    [IO.File]::WriteAllText($candidate, 'candidate-binary')
    $digest = (Get-FileHash -Algorithm SHA256 -Path $candidate).Hash.ToLower()
    $manifest = @(
        ''
        'truncated-line-without-filename'
        "$digest  decepticon-windows-arm64.exe"
        "$digest  decepticon-windows-amd64.exe"
    ) -join "`n"
    $script:manifest = $manifest
    $script:candidate = $candidate
    function Invoke-WebRequest {
        param($Uri, $OutFile, [switch]$UseBasicParsing)
        if ($Uri -like '*checksums.txt') { [IO.File]::WriteAllText($OutFile, $script:manifest) }
        elseif ($Uri -like '*decepticon-windows-amd64.exe') { Copy-Item -LiteralPath $script:candidate -Destination $OutFile }
        else { throw "unexpected download: $Uri" }
    }
    Install-LauncherBinary '2.2.2' 'amd64' $root $bin
    if ([IO.File]::ReadAllText((Join-Path $bin 'decepticon.exe')) -ne 'candidate-binary') { throw 'verified launcher was not installed' }
    if (([IO.File]::ReadAllText((Join-Path $root '.version'))).Trim() -ne '2.2.2') { throw 'version marker was not committed' }
    if (@(Get-ChildItem $bin -Filter '.*').Count -ne 0) { throw 'staging file leaked after success' }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue

    # A checksum manifest download failure reports the cause, keeps prior files,
    # and does not tell the user to disable verification.
    $result = Invoke-HarnessCase @'
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    if ($Uri -like '*checksums.txt') { throw 'injected network failure' }
    [IO.File]::WriteAllText($OutFile, 'candidate-binary')
}
'@
    if ($result.ExitCode -ne 1) { throw "manifest download failure exit code was $($result.ExitCode)" }
    if ($result.Output -notmatch 'Failed to download checksums\.txt for v2\.2\.2') { throw 'manifest download failure lacks release context' }
    if ($result.Output -notmatch 'injected network failure') { throw 'manifest download failure hides the underlying error' }
    if ($result.Output -match 'DECEPTICON_SKIP_VERIFY') { throw 'manifest download failure suggests disabling verification' }
    Assert-PriorPreserved $result.Root
    Remove-Item -LiteralPath $result.Root -Recurse -Force -ErrorAction SilentlyContinue

    # A launcher hash read failure reports the cause and keeps prior files.
    $result = Invoke-HarnessCase @'
function Get-Sha256 { param($Path) throw 'injected hash failure' }
function Invoke-WebRequest {
    param($Uri, $OutFile, [switch]$UseBasicParsing)
    if ($Uri -like '*checksums.txt') {
        [IO.File]::WriteAllText($OutFile, ([string]::new('0', 64)) + '  decepticon-windows-amd64.exe')
    } else {
        [IO.File]::WriteAllText($OutFile, 'candidate-binary')
    }
}
'@
    if ($result.ExitCode -ne 1) { throw "hash failure exit code was $($result.ExitCode)" }
    if ($result.Output -notmatch 'Could not hash decepticon-windows-amd64\.exe') { throw 'hash failure lacks the verified file name' }
    if ($result.Output -notmatch 'injected hash failure') { throw 'hash failure hides the underlying error' }
    Assert-PriorPreserved $result.Root
    Remove-Item -LiteralPath $result.Root -Recurse -Force -ErrorAction SilentlyContinue

    # A launcher download failure reports the cause and keeps prior files.
    $result = Invoke-HarnessCase @'
function Invoke-WebRequest { param($Uri, $OutFile, [switch]$UseBasicParsing) throw 'injected binary download failure' }
'@
    if ($result.ExitCode -ne 1) { throw "launcher download failure exit code was $($result.ExitCode)" }
    if ($result.Output -notmatch 'Failed to download decepticon-windows-amd64\.exe for v2\.2\.2') { throw 'launcher download failure lacks artifact context' }
    if ($result.Output -notmatch 'injected binary download failure') { throw 'launcher download failure hides the underlying error' }
    Assert-PriorPreserved $result.Root
    Remove-Item -LiteralPath $result.Root -Recurse -Force -ErrorAction SilentlyContinue

    Write-Host 'PASS: Windows installer reports verification failure causes, keeps prior files, and parses manifests safely under StrictMode'
} finally {
    $env:DECEPTICON_SKIP_VERIFY = $priorSkip
    if ($null -ne $fixture) { Remove-Item -LiteralPath $fixture -Recurse -Force -ErrorAction SilentlyContinue }
}
