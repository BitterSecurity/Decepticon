$ErrorActionPreference = 'Stop'
$installer = Join-Path (Split-Path $PSScriptRoot -Parent) 'scripts/install.ps1'
$child = Join-Path ([IO.Path]::GetTempPath()) ('decepticon-stable-test-' + [guid]::NewGuid().ToString('N') + '.ps1')
$source = @'
param([string]$Scenario, [string]$Installer)
$ErrorActionPreference = 'Stop'
$env:CHANNEL = if ($Scenario -eq 'latest') { 'latest' } else { 'stable' }
if ($Scenario -eq 'override') { $env:DECEPTICON_VERSION = '3.0.0' }
else { Remove-Item Env:DECEPTICON_VERSION -ErrorAction SilentlyContinue }
$text = [IO.File]::ReadAllText($Installer)
$text = [regex]::Replace($text, '(?m)^Main\s*$', '')
. ([scriptblock]::Create($text))
function Invoke-RestMethod {
    param($Uri, $Headers)
    if ($Scenario -eq 'unavailable') { throw 'simulated network failure' }
    if ($Uri -like '*/stable-approval.json') {
        if ($Scenario -eq 'bad-policy') {
            return [pscustomobject]@{ status = 'approved'; version = '3.0.0-rc.1'; evidence = $null }
        }
        if ($Scenario -eq 'hold') {
            return [pscustomobject]@{ status = 'hold'; version = '2.2.2'; evidence = $null }
        }
        return [pscustomobject]@{
            status = 'approved'; version = '3.0.0'
            evidence = if ($Scenario -eq 'bad-evidence') {
                'https://example.org/pull/123'
            } else {
                'https://github.com/BitterSecurity/Decepticon/pull/123'
            }
        }
    }
    if ($Uri -like '*/releases/tags/*') {
        $age = if ($Scenario -eq 'approved-young') { 6 } else { 8 }
        $version = if ($Scenario -eq 'hold') { '2.2.2' } else { '3.0.0' }
        return [pscustomobject]@{
            tag_name = if ($Scenario -eq 'wrong-tag') { 'v3.0.1' } else { "v$version" }
            draft = $Scenario -eq 'draft'; prerelease = $Scenario -eq 'prerelease'
            published_at = [datetimeoffset]::UtcNow.AddDays(-$age).ToString('o')
        }
    }
    if ($Uri -like '*/releases/latest' -and $Scenario -eq 'latest') {
        return [pscustomobject]@{ tag_name = 'v3.0.0' }
    }
    throw "unexpected request: $Uri"
}
Write-Output "VERSION=$(Resolve-Version)"
'@
try {
    [IO.File]::WriteAllText($child, $source)
    foreach ($case in @(
        @{ scenario = 'hold'; code = 0; version = '2.2.2' },
        @{ scenario = 'approved-old'; code = 0; version = '3.0.0' },
        @{ scenario = 'override'; code = 0; version = '3.0.0' },
        @{ scenario = 'latest'; code = 0; version = '3.0.0' },
        @{ scenario = 'approved-young'; code = 1; version = $null },
        @{ scenario = 'bad-policy'; code = 1; version = $null },
        @{ scenario = 'bad-evidence'; code = 1; version = $null },
        @{ scenario = 'draft'; code = 1; version = $null },
        @{ scenario = 'prerelease'; code = 1; version = $null },
        @{ scenario = 'wrong-tag'; code = 1; version = $null },
        @{ scenario = 'unavailable'; code = 1; version = $null }
    )) {
        $output = & pwsh -NoProfile -File $child $case.scenario $installer 2>&1
        if ($LASTEXITCODE -ne $case.code) {
            throw "$($case.scenario): exit $LASTEXITCODE instead of $($case.code): $output"
        }
        if ($case.version -and $output -notcontains "VERSION=$($case.version)") {
            throw "$($case.scenario): unexpected version: $output"
        }
        if (-not $case.version -and @($output | Where-Object { $_ -like 'VERSION=*' }).Count -ne 0) {
            throw "$($case.scenario): accepted a failed selection: $output"
        }
    }
    Write-Host 'PASS: PowerShell installer selects reviewed stable versions and fails closed'
    # A rejected child scenario is expected; do not leave its exit code in the
    # calling PowerShell process (the CI step invokes this script inline).
    $global:LASTEXITCODE = 0
} finally {
    Remove-Item -LiteralPath $child -Force -ErrorAction SilentlyContinue
}
