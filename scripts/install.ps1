# ─────────────────────────────────────────────────────────────────────
# Decepticon — Windows installer (PowerShell)
#
# The Windows-native counterpart of scripts/install.sh. Windows 10/11 ship
# Windows PowerShell 5.1; this script also runs unchanged under PowerShell 7+.
#
# Usage (download and inspect before running):
#   $installer = Join-Path $env:TEMP 'decepticon-install.ps1'
#   Invoke-WebRequest https://decepticon.red/install.ps1 -OutFile $installer
#   $installerSource = Get-Content -Raw -Encoding UTF8 -LiteralPath $installer
#   $installerSource
#   & ([scriptblock]::Create($installerSource))
#
# Environment variables:
#   DECEPTICON_VERSION   — install a specific version (overrides CHANNEL)
#   CHANNEL              — stable (reviewed version) or latest (default)
#   DECEPTICON_HOME      — install directory (default: %USERPROFILE%\.decepticon)
#   SKIP_PULL            — set to "true" to skip the Docker image pull
#   DECEPTICON_SKIP_VERIFY — set to "1" to opt out of checksum and signature
#                            verification. The installer prints a warning and
#                            does not ask again. Do not set this in CI by accident.
# ─────────────────────────────────────────────────────────────────────

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Repo        = 'BitterSecurity/Decepticon'
$Branch      = if ($env:BRANCH) { $env:BRANCH } else { 'main' }
$RawBase     = "https://raw.githubusercontent.com/$Repo/$Branch"
$ReleaseBase = "https://github.com/$Repo/releases/download"
# Pinned upstream verifier for Docker-only hosts. It receives public assets,
# not the host Docker socket or installation secrets.
$CosignImage = 'ghcr.io/sigstore/cosign/cosign@sha256:14c59b6bf8c81a92558aef3628978860e0ca4997797cff8d1bb363d61266134d'

function Write-Info    { param($m) Write-Host $m -ForegroundColor DarkGray }
function Write-Success { param($m) Write-Host $m -ForegroundColor Green }
function Write-Warn    { param($m) Write-Host $m -ForegroundColor Yellow }
function Write-Err     { param($m) Write-Host $m -ForegroundColor Red }

function Test-Command { param($Name) [bool](Get-Command $Name -ErrorAction SilentlyContinue) }

# ── Pre-flight checks ────────────────────────────────────────────────
function Invoke-Preflight {
    if (-not (Test-Command 'docker')) {
        Write-Err 'Error: Docker is required but not installed.'
        Write-Info 'Install Docker Desktop: https://docs.docker.com/desktop/install/windows-install/'
        exit 1
    }
    try { docker info *> $null } catch {
        Write-Err 'Error: Docker daemon is not running.'
        Write-Info 'Start Docker Desktop and re-run the installer.'
        exit 1
    }
    if ($LASTEXITCODE -ne 0) {
        Write-Err 'Error: Docker daemon is not running. Start Docker Desktop and re-run.'
        exit 1
    }
    try { docker compose version *> $null } catch {
        Write-Err 'Error: Docker Compose v2 is required (bundled with Docker Desktop).'
        exit 1
    }
}

# ── Architecture detection ───────────────────────────────────────────
function Get-Arch {
    $a = $env:PROCESSOR_ARCHITECTURE
    switch ($a) {
        'AMD64' { return 'amd64' }
        'ARM64' { return 'arm64' }
        'x86'   { Write-Err '32-bit Windows is not supported.'; exit 1 }
        default { Write-Err "Unsupported architecture: $a"; exit 1 }
    }
}

# ── Version resolution ───────────────────────────────────────────────
function Resolve-Version {
    if ($env:DECEPTICON_VERSION) { return $env:DECEPTICON_VERSION }
    if ($env:CHANNEL -and $env:CHANNEL.Trim().ToLowerInvariant() -eq 'stable') {
        Write-Info 'Fetching reviewed stable version...'
        try {
            $decision = Invoke-RestMethod -Uri "https://raw.githubusercontent.com/$Repo/main/.github/stable-approval.json" `
                -Headers @{ 'User-Agent' = 'decepticon-installer' }
            if ($decision.status -notin @('hold', 'approved') -or
                $decision.version -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
                throw 'Invalid stable decision.'
            }
            if ($decision.status -eq 'approved' -and
                $decision.evidence -cnotmatch '^https://github\.com/BitterSecurity/Decepticon/(pull|issues|actions/runs)/[1-9][0-9]*$') {
                throw 'Invalid stable qualification evidence.'
            }
            $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/tags/v$($decision.version)" `
                -Headers @{ 'User-Agent' = 'decepticon-installer' }
            if ($rel.tag_name -cne "v$($decision.version)" -or $rel.draft -or $rel.prerelease) {
                throw 'Stable decision does not name a final release.'
            }
            if ($decision.status -eq 'approved' -and
                ([datetimeoffset]::UtcNow - [datetimeoffset]::Parse($rel.published_at)) -lt [timespan]::FromDays(7)) {
                throw 'Approved stable release has not completed the seven-day soak.'
            }
            return $decision.version
        } catch {
            Write-Err "Could not resolve the reviewed stable release: $_"
            exit 1
        }
    }
    Write-Info 'Fetching latest version...'
    try {
        $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" `
            -Headers @{ 'User-Agent' = 'decepticon-installer' }
        return ($rel.tag_name -replace '^v', '')
    } catch {
        Write-Err 'Could not resolve a release version automatically.'
        Write-Err "Set DECEPTICON_VERSION explicitly from https://github.com/$Repo/releases"
        exit 1
    }
}

function Assert-CompatibleHome {
    param([string]$Version, [string]$InstallDir)
    if ($Version -cnotmatch '^v?([0-9]+)\.' -or [int]$Matches[1] -lt 3) { return }
    $marker = Join-Path $InstallDir '.version'
    if (Test-Path -LiteralPath $marker) {
        $installed = [string](Get-Content -LiteralPath $marker -TotalCount 1)
        $installed = $installed.Trim()
        if ($installed -cmatch '^v?([0-9]+)\.' -and [int]$Matches[1] -ge 3) { return }
    } elseif (-not (Test-Path -LiteralPath (Join-Path $InstallDir '.env')) -and
              -not (Test-Path -LiteralPath (Join-Path $InstallDir 'docker-compose.yml'))) {
        return
    }
    throw "v$Version cannot be installed over an existing v2 or unknown Decepticon home. Keep $InstallDir and its Compose volumes; choose a separate DECEPTICON_HOME and DECEPTICON_STACK_NAME. See https://github.com/$Repo/blob/v3.0.0/docs/migration/v2-to-v3.md"
}

# ── SHA-256 helpers ──────────────────────────────────────────────────
function Get-Sha256 { param($Path) (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLower() }

function Test-SkipVerify { $env:DECEPTICON_SKIP_VERIFY -eq '1' }

function Write-SkipVerify {
    Write-Warn 'DECEPTICON_SKIP_VERIFY=1 is set.'
    Write-Warn 'Checksum and signature checks are off for this install.'
    Write-Warn 'A compromised release or download can then execute as your user.'
    Write-Warn 'Unset it unless you reviewed this script and the files it downloads.'
}

function Test-VersionAtLeast {
    param($Version, $Minimum)
    $left = ($Version -split '-', 2)[0].Split('.')
    $right = $Minimum.Split('.')
    for ($i = 0; $i -lt 3; $i++) {
        $av = if ($i -lt $left.Count) { [int]($left[$i] -replace '\D', '') } else { 0 }
        $bv = if ($i -lt $right.Count) { [int]$right[$i] } else { 0 }
        if ($av -gt $bv) { return $true }
        if ($av -lt $bv) { return $false }
    }
    return $true
}

$script:UnsignedWarned = $false
function Invoke-CosignContainerVerification {
    param($Bundle, $Path, $Identity)
    $stage = Join-Path $env:TEMP ('decepticon-verifier-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        Copy-Item -LiteralPath $Bundle -Destination (Join-Path $stage 'bundle')
        Copy-Item -LiteralPath $Path -Destination (Join-Path $stage 'blob')
        docker run --rm --read-only --cap-drop=ALL `
            --security-opt no-new-privileges --tmpfs '/tmp:rw,mode=1777' `
            --mount "type=bind,source=$stage,target=/verify,readonly" `
            -e HOME=/tmp $CosignImage verify-blob `
            --bundle /verify/bundle --certificate-identity $Identity `
            --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' `
            /verify/blob
        if ($LASTEXITCODE -ne 0) { throw "Containerized cosign verification failed with exit code $LASTEXITCODE" }
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Assert-AssetSignature {
    param($Name, $Path, $Version)
    $bundleUrl = "$ReleaseBase/v$Version/$Name.bundle"
    $bundle = Join-Path $env:TEMP "$Name.bundle"
    $found = $true
    try {
        Invoke-WebRequest -Uri $bundleUrl -OutFile $bundle
    } catch {
        $found = $false
    }
    if ($found) {
        $ok = $false
        $usedContainer = $false
        $identity = "https://github.com/BitterSecurity/Decepticon/.github/workflows/release.yml@refs/tags/v$Version"
        try {
            if (Test-Command 'cosign') {
                & cosign verify-blob `
                    --bundle $bundle --certificate-identity $identity `
                    --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' `
                    $Path
            } else {
                $usedContainer = $true
                Write-Info "Verifying $Name with a digest-pinned cosign container."
                Invoke-CosignContainerVerification $bundle $Path $identity
            }
            if ($LASTEXITCODE -eq 0) { $ok = $true }
        } catch {
            $ok = $false
        }
        Remove-Item -LiteralPath $bundle -ErrorAction SilentlyContinue
        if (-not $ok) {
            if ($usedContainer -and (Test-SkipVerify)) { Write-SkipVerify; return }
            Write-Err "Sigstore verification failed for $Name. Refusing to continue."
            exit 1
        }
        Write-Info "Verified Sigstore bundle for $Name."
        return
    }
    Remove-Item -LiteralPath $bundle -ErrorAction SilentlyContinue
    if (Test-VersionAtLeast $Version '2.3.0') {
        Write-Err "v$Version must publish $Name.bundle. Refusing an unsigned release."
        if (Test-SkipVerify) { Write-SkipVerify; return }
        exit 1
    }
    if (-not $script:UnsignedWarned) {
        $script:UnsignedWarned = $true
        Write-Warn "v$Version has no Sigstore bundle for $Name."
        Write-Warn 'SHA-256 still runs. It detects corruption, not a release signed by the same account that published the checksum.'
    }
}

function Assert-Sha256 {
    param($Path, $Expected, $Label)
    if (-not $Expected) {
        Write-Err "Integrity check failed: no checksum recorded for $Label."
        if (Test-SkipVerify) {
            Write-SkipVerify
            return
        }
        exit 1
    }
    $actual = Get-Sha256 $Path
    if ($actual -ne $Expected.ToLower()) {
        Write-Err "Checksum mismatch for $Label - possible tampering or partial download."
        Write-Err "  expected: $Expected"
        Write-Err "  got:      $actual"
        exit 1
    }
}

# Keep the installed launcher and version marker until the candidate has
# downloaded and passed the release checksum. The backup is retained if a
# failed replacement cannot be restored automatically.
function Install-LauncherBinary {
    param($Version, $Arch, $InstallDir, $BinDir)
    $binaryName = "decepticon-windows-$Arch.exe"
    $binaryPath = Join-Path $BinDir 'decepticon.exe'
    $stage = Join-Path $BinDir ('.decepticon.download.' + [guid]::NewGuid().ToString('N'))
    $backup = Join-Path $BinDir ('.decepticon.backup.' + [guid]::NewGuid().ToString('N'))
    $marker = Join-Path $InstallDir '.version'
    $markerStage = Join-Path $InstallDir ('.version.tmp.' + [guid]::NewGuid().ToString('N'))
    $markerBackup = Join-Path $InstallDir ('.version.backup.' + [guid]::NewGuid().ToString('N'))
    $sumsPath = Join-Path $InstallDir ('.checksums.tmp.' + [guid]::NewGuid().ToString('N'))
    if (Test-Path -LiteralPath $binaryPath -PathType Container) {
        throw "Launcher path is a directory: $binaryPath"
    }
    $hadBinary = Test-Path -LiteralPath $binaryPath
    $committed = $false
    Write-Info "Downloading launcher binary ($binaryName)..."
    try {
        Invoke-WebRequest -Uri "$ReleaseBase/v$Version/$binaryName" -OutFile $stage
        if ($env:DECEPTICON_SKIP_VERIFY -ne '1') {
            Invoke-WebRequest -Uri "$ReleaseBase/v$Version/checksums.txt" -OutFile $sumsPath
            Assert-AssetSignature 'checksums.txt' $sumsPath $Version
            $expected = $null
            foreach ($line in Get-Content -LiteralPath $sumsPath) {
                $p = $line -split '\s+', 2 | Where-Object { $_ }
                if ($p.Count -eq 2 -and $p[1].Trim() -eq $binaryName) { $expected = $p[0].Trim() }
            }
            Assert-Sha256 $stage $expected $binaryName
        }
        Set-Content -LiteralPath $markerStage -Value $Version
        if ($hadBinary) { Move-Item -LiteralPath $binaryPath -Destination $backup -ErrorAction Stop }
        try {
            Move-Item -LiteralPath $stage -Destination $binaryPath -ErrorAction Stop
            if (Test-Path -LiteralPath $marker) {
                [IO.File]::Replace($markerStage, $marker, $markerBackup)
            } else {
                Move-Item -LiteralPath $markerStage -Destination $marker -ErrorAction Stop
            }
            $committed = $true
        } finally {
            if (-not $committed) {
                if (Test-Path -LiteralPath $binaryPath) { Remove-Item -LiteralPath $binaryPath -Force }
                if ($hadBinary -and (Test-Path -LiteralPath $backup)) {
                    Move-Item -LiteralPath $backup -Destination $binaryPath -ErrorAction Stop
                }
            }
        }
    } finally {
        Remove-Item -LiteralPath $stage, $markerStage, $sumsPath -ErrorAction SilentlyContinue
        if ($committed) {
            Remove-Item -LiteralPath $backup, $markerBackup -ErrorAction SilentlyContinue
        }
    }
    Write-Success "Launcher installed to $binaryPath"
}

function Invoke-ComposePullWithRenderOnlySecrets {
    $secrets = @('LITELLM_MASTER_KEY', 'LITELLM_SALT_KEY', 'QUANTUM_STORE_JOURNAL_KEY_HEX', 'QUANTUM_ASSISTANT_JOURNAL_KEY_HEX', 'QUANTUM_CRON_AUTH_KEY_HEX', 'POSTGRES_PASSWORD', 'NEO4J_PASSWORD', 'BHCE_POSTGRES_PASSWORD', 'BHCE_NEO4J_PASSWORD', 'BHCE_DEFAULT_ADMIN_PASSWORD', 'BHCE_JWT_SIGNING_KEY')
    $previous = @{}
    try {
        foreach ($key in $secrets) {
            $previous[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
            [Environment]::SetEnvironmentVariable($key, 'decepticon-render-only-placeholder', 'Process')
        }
        $global:LASTEXITCODE = 0
        docker compose --profile cli pull
        if ($LASTEXITCODE -ne 0) {
            throw "Docker image pull failed with exit code $LASTEXITCODE"
        }
    } finally {
        foreach ($key in $previous.Keys) {
            [Environment]::SetEnvironmentVariable($key, $previous[$key], 'Process')
        }
    }
}

# ── Main ─────────────────────────────────────────────────────────────
function Main {
    Write-Host ''
    Write-Host 'Decepticon' -ForegroundColor White -NoNewline
    Write-Host ' - Windows Installer'
    Write-Host ''

    Invoke-Preflight
    if (Test-SkipVerify) { Write-SkipVerify }

    $version    = Resolve-Version
    $arch       = Get-Arch
    $installDir = if ($env:DECEPTICON_HOME) { $env:DECEPTICON_HOME } else { Join-Path $env:USERPROFILE '.decepticon' }
    $binDir     = Join-Path $installDir 'bin'
    Assert-CompatibleHome $version $installDir

    Write-Info "Installing Decepticon $version  (windows/$arch)"
    Write-Info "Directory: $installDir"
    Write-Host ''

    New-Item -ItemType Directory -Force -Path $installDir, $binDir, (Join-Path $installDir 'config'), (Join-Path $installDir 'workspace') | Out-Null

    # ── Config files (pinned to the release tag) ─────────────────────
    $rawBase = "https://raw.githubusercontent.com/$Repo/v$version"
    Write-Info 'Downloading configuration files...'
    Invoke-WebRequest -Uri "$rawBase/docker-compose.yml" -OutFile (Join-Path $installDir 'docker-compose.yml')
    Invoke-WebRequest -Uri "$rawBase/.env.example"       -OutFile (Join-Path $installDir '.env.example')
    Invoke-WebRequest -Uri "$rawBase/config/litellm.yaml" -OutFile (Join-Path $installDir 'config\litellm.yaml')

    $envFile = Join-Path $installDir '.env'
    $selectedChannel = if ($env:CHANNEL -and $env:CHANNEL.Trim().ToLowerInvariant() -eq 'stable') { 'stable' } else { 'latest' }

    # Verify config files against the release-pinned manifest.
    if ($env:DECEPTICON_SKIP_VERIFY -ne '1') {
        $manifestPath = Join-Path $installDir '.config-checksums.txt'
        try {
            Invoke-WebRequest -Uri "$ReleaseBase/v$version/config-checksums.txt" -OutFile $manifestPath
            Assert-AssetSignature 'config-checksums.txt' $manifestPath $version
        } catch {
            Write-Err "Failed to download config-checksums.txt for v$version (pre-1.0.27 release?)."
            Write-Err 'Install a newer release or set DECEPTICON_SKIP_VERIFY=1 to opt out.'
            exit 1
        }
        Write-Info 'Verifying configuration files against release manifest...'
        foreach ($line in Get-Content -LiteralPath $manifestPath) {
            $parts = $line -split '\s+', 2 | Where-Object { $_ }
            if ($parts.Count -ne 2) { continue }
            $target = Join-Path $installDir ($parts[1].Trim())
            if (Test-Path -LiteralPath $target) { Assert-Sha256 $target $parts[0].Trim() $parts[1].Trim() }
        }
        Remove-Item -LiteralPath $manifestPath -ErrorAction SilentlyContinue
    }
    Write-Success 'Configuration files downloaded.'

    # ── Launcher binary ──────────────────────────────────────────────
    Install-LauncherBinary $version $arch $installDir $binDir

    # ── PATH (user scope) ────────────────────────────────────────────
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $binDir) {
        [Environment]::SetEnvironmentVariable('Path', "$userPath;$binDir", 'User')
        $env:Path = "$env:Path;$binDir"
        Write-Info "Added $binDir to your user PATH."
    } else {
        Write-Info "PATH already includes $binDir"
    }

    # ── Docker images ────────────────────────────────────────────────
    if ($env:SKIP_PULL -ne 'true') {
        Write-Host ''
        Write-Info 'Pulling Docker images (this may take a few minutes)...'
        Push-Location $installDir
        $env:DECEPTICON_VERSION = $version
        $env:DECEPTICON_HOME    = $installDir
        # Required Compose secrets are placeholders until onboarding. Scope
        # them to pull so irm | iex cannot leave them in the caller's shell.
        try {
            Invoke-ComposePullWithRenderOnlySecrets
        } catch {
            Write-Err 'Docker image pull failed; Decepticon installation is incomplete.'
            Write-Err 'Rerun the installer to fetch the missing versioned images.'
            throw
        } finally {
            Pop-Location
        }
    }

    $channelMarker = Join-Path $installDir '.install-channel'
    if (-not (Test-Path -LiteralPath $envFile)) {
        [IO.File]::WriteAllText($channelMarker, "$selectedChannel`n")
    } else {
        if (-not (Select-String -LiteralPath $envFile -Pattern '^DECEPTICON_CHANNEL=' -Quiet)) {
            Add-Content -LiteralPath $envFile -Value "DECEPTICON_CHANNEL=$selectedChannel"
        }
        if (Test-Path -LiteralPath $channelMarker) {
            Remove-Item -LiteralPath $channelMarker -Force
        }
    }

    Write-Host ''
    Write-Success '─────────────────────────────────────────────'
    Write-Success '  Decepticon installed successfully!'
    Write-Success '─────────────────────────────────────────────'
    Write-Host ''
    Write-Host '  1. Configure your API keys:  ' -NoNewline; Write-Host 'decepticon onboard' -ForegroundColor White
    Write-Host '  2. Start Decepticon:         ' -NoNewline; Write-Host 'decepticon' -ForegroundColor White
    Write-Host ''
    Write-Info '  Open a new terminal so the updated PATH takes effect.'
    Write-Host ''
}

Main
