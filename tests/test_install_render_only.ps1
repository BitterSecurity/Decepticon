$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$source = [IO.File]::ReadAllText($installer)
$source = [regex]::Replace($source, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($source))

$secrets = @('LITELLM_MASTER_KEY', 'LITELLM_SALT_KEY', 'POSTGRES_PASSWORD', 'QUANTUM_ASSISTANT_JOURNAL_KEY_HEX', 'QUANTUM_CRON_AUTH_KEY_HEX', 'NEO4J_PASSWORD', 'BHCE_POSTGRES_PASSWORD', 'BHCE_NEO4J_PASSWORD', 'BHCE_DEFAULT_ADMIN_PASSWORD', 'BHCE_JWT_SIGNING_KEY')
$original = @{}
foreach ($key in $secrets) { $original[$key] = [Environment]::GetEnvironmentVariable($key, 'Process') }
$priorExitVariable = Get-Variable -Name LASTEXITCODE -Scope Global -ErrorAction SilentlyContinue
$originalExitCode = if ($null -ne $priorExitVariable) { $priorExitVariable.Value } else { $null }
$originalTemp = [Environment]::GetEnvironmentVariable('TEMP', 'Process')
$signatureTemp = Join-Path ([IO.Path]::GetTempPath()) ('decepticon-signature-test-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $signatureTemp | Out-Null
$script:failPull = $false
$script:exitPull = $false
$script:containerCalls = 0
function docker {
    if ($args[0] -eq 'run') {
        $script:containerCalls++
        if ($args -notcontains $CosignImage) { throw 'verifier image was not pinned by digest' }
        if ($args -notcontains '--read-only') { throw 'verifier container was writable' }
        if (($args -join ' ') -match 'docker\.sock') { throw 'verifier received the Docker socket' }
        $mount = @($args | Where-Object { $_ -like 'type=bind,source=*' })[0]
        if ($mount -notmatch 'source=(.+),target=/verify,readonly') { throw 'missing read-only verifier mount' }
        $script:verifierStage = $Matches[1]
        if ((Get-Content -Raw (Join-Path $script:verifierStage 'bundle')).Trim() -ne 'bundle') { throw 'bundle was not staged' }
        if ((Get-Content -Raw (Join-Path $script:verifierStage 'blob')).Trim() -ne 'blob') { throw 'blob was not staged' }
        $global:LASTEXITCODE = 0
        return
    }
    if ($args -join ' ' -ne 'compose --profile cli pull') { throw "unexpected Docker invocation: $args" }
    foreach ($key in $secrets) {
        if ([Environment]::GetEnvironmentVariable($key, 'Process') -ne 'decepticon-render-only-placeholder') {
            throw "missing render-only placeholder for $key during pull"
        }
    }
    if ($script:failPull) { throw 'simulated pull failure' }
    if ($script:exitPull) { $global:LASTEXITCODE = 17 }
}
function Invoke-WebRequest {
    param($Uri, $OutFile)
    if ($Uri -notlike '*.bundle') { throw "unexpected signature URL: $Uri" }
    Set-Content -LiteralPath $OutFile -Value 'bundle'
}
function cosign {
    $identity = $null
    for ($i = 0; $i -lt $args.Count - 1; $i++) {
        if ($args[$i] -eq '--certificate-identity') { $identity = $args[$i + 1]; break }
    }
    if ($identity -ne $script:expectedIdentity) { throw "unexpected certificate identity: $identity" }
    $global:LASTEXITCODE = 0
}

try {
    foreach ($mode in @('success', 'throw', 'exit')) {
        $script:failPull = $mode -eq 'throw'
        $script:exitPull = $mode -eq 'exit'
        [Environment]::SetEnvironmentVariable($secrets[0], 'existing-installation-secret', 'Process')
        [Environment]::SetEnvironmentVariable($secrets[1], $null, 'Process')
        $threw = $false
        try { Invoke-ComposePullWithRenderOnlySecrets } catch { $threw = $true }
        if ($threw -ne ($mode -ne 'success')) { throw "pull failure state = $threw, mode = $mode" }
        if ([Environment]::GetEnvironmentVariable($secrets[0], 'Process') -ne 'existing-installation-secret') {
            throw 'existing Process secret was not restored'
        }
        if (-not [string]::IsNullOrEmpty([Environment]::GetEnvironmentVariable($secrets[1], 'Process'))) {
            throw 'previously empty Process secret leaked after pull'
        }
        foreach ($key in $secrets[2..($secrets.Length - 1)]) {
            $restored = [Environment]::GetEnvironmentVariable($key, 'Process')
            $expected = $original[$key]
            if ([string]::IsNullOrEmpty($restored) -and [string]::IsNullOrEmpty($expected)) { continue }
            if ($restored -ne $expected) {
                throw "Process secret $key was not restored"
            }
        }
    }
    $env:TEMP = $signatureTemp
    foreach ($version in @('3.0.0-rc.1', '3.0.0')) {
        $script:expectedIdentity = "https://github.com/BitterSecurity/Decepticon/.github/workflows/release.yml@refs/tags/v$version"
        Assert-AssetSignature 'checksums.txt' (Join-Path $signatureTemp 'artifact') $version
    }
    Set-Content -LiteralPath (Join-Path $signatureTemp 'artifact') -Value 'blob'
    function Test-Command { param($Name) if ($Name -eq 'cosign') { return $false }; [bool](Get-Command $Name -ErrorAction SilentlyContinue) }
    Assert-AssetSignature 'checksums.txt' (Join-Path $signatureTemp 'artifact') '3.0.0-rc.1'
    if ($script:containerCalls -ne 1) { throw 'container verifier was not used exactly once' }
    if (Test-Path -LiteralPath $script:verifierStage) { throw 'verifier stage was not removed' }
    Write-Host 'PASS: render-only secrets scoped to success, thrown errors and nonzero Docker exits'
} finally {
    [Environment]::SetEnvironmentVariable('TEMP', $originalTemp, 'Process')
    Remove-Item -LiteralPath $signatureTemp -Recurse -Force -ErrorAction SilentlyContinue
    foreach ($key in $secrets) { [Environment]::SetEnvironmentVariable($key, $original[$key], 'Process') }
    if ($null -ne $priorExitVariable) {
        $global:LASTEXITCODE = $originalExitCode
    } else {
        Remove-Variable -Name LASTEXITCODE -Scope Global -ErrorAction SilentlyContinue
    }
}
