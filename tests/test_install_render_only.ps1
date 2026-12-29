$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$source = [IO.File]::ReadAllText($installer)
$source = [regex]::Replace($source, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($source))

$secrets = @('LITELLM_MASTER_KEY', 'LITELLM_SALT_KEY', 'POSTGRES_PASSWORD', 'NEO4J_PASSWORD', 'BHCE_POSTGRES_PASSWORD', 'BHCE_NEO4J_PASSWORD', 'BHCE_DEFAULT_ADMIN_PASSWORD', 'BHCE_JWT_SIGNING_KEY')
$original = @{}
foreach ($key in $secrets) { $original[$key] = [Environment]::GetEnvironmentVariable($key, 'Process') }
$priorExitVariable = Get-Variable -Name LASTEXITCODE -Scope Global -ErrorAction SilentlyContinue
$originalExitCode = if ($null -ne $priorExitVariable) { $priorExitVariable.Value } else { $null }
$script:failPull = $false
$script:exitPull = $false
function docker {
    if ($args -join ' ' -ne 'compose --profile cli pull') { throw "unexpected Docker invocation: $args" }
    foreach ($key in $secrets) {
        if ([Environment]::GetEnvironmentVariable($key, 'Process') -ne 'decepticon-render-only-placeholder') {
            throw "missing render-only placeholder for $key during pull"
        }
    }
    if ($script:failPull) { throw 'simulated pull failure' }
    if ($script:exitPull) { $global:LASTEXITCODE = 17 }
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
    Write-Host 'PASS: render-only secrets scoped to success, thrown errors and nonzero Docker exits'
} finally {
    foreach ($key in $secrets) { [Environment]::SetEnvironmentVariable($key, $original[$key], 'Process') }
    if ($null -ne $priorExitVariable) {
        $global:LASTEXITCODE = $originalExitCode
    } else {
        Remove-Variable -Name LASTEXITCODE -Scope Global -ErrorAction SilentlyContinue
    }
}
