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
#   DECEPTICON_VERSION   — install a specific version (default: latest)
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
    Write-Info 'Fetching latest version...'
    try {
        $rel = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" `
            -Headers @{ 'User-Agent' = 'decepticon-installer' } -UseBasicParsing
        return ($rel.tag_name -replace '^v', '')
    } catch {
        Write-Err 'Could not resolve a release version automatically.'
        Write-Err "Set DECEPTICON_VERSION explicitly from https://github.com/$Repo/releases"
        exit 1
    }
}

# ── SHA-256 helpers ──────────────────────────────────────────────────
function Get-Sha256 { param($Path) (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLower() }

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
function Assert-AssetSignature {
    param($Name, $Path, $Version)
    $bundleUrl = "$ReleaseBase/v$Version/$Name.bundle"
    $bundle = Join-Path $env:TEMP "$Name.bundle"
    $found = $true
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $bundleUrl -OutFile $bundle
    } catch {
        $found = $false
    }
    if ($found) {
        if (-not (Test-Command 'cosign')) {
            Remove-Item $bundle -ErrorAction SilentlyContinue
            Write-Err "v$Version publishes a Sigstore bundle for $Name, but cosign is not on PATH."
            Write-Err 'Install cosign: https://docs.sigstore.dev/cosign/system_config/installation/'
            if (Test-SkipVerify) { Write-SkipVerify; return }
            exit 1
        }
        $ok = $false
        try {
            & cosign verify-blob --yes `
                --bundle $bundle `
                --certificate-identity-regexp '^https://github.com/BitterSecurity/Decepticon/\.github/workflows/release\.yml@refs/tags/v[0-9]+\.[0-9]+\.[0-9]+$' `
                --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' `
                $Path
            if ($LASTEXITCODE -eq 0) { $ok = $true }
        } catch {
            $ok = $false
        }
        Remove-Item $bundle -ErrorAction SilentlyContinue
        if (-not $ok) {
            Write-Err "Sigstore verification failed for $Name. Refusing to continue."
            exit 1
        }
        Write-Info "Verified Sigstore bundle for $Name."
        return
    }
    Remove-Item $bundle -ErrorAction SilentlyContinue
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
    try {
        $actual = Get-Sha256 $Path
    } catch {
        Write-Err "Could not hash $Label for SHA-256 verification: $($_.Exception.Message)"
        Write-Err 'If security software is still scanning the file, re-run after the scan finishes.'
        exit 1
    }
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
        try {
            Invoke-WebRequest -UseBasicParsing -Uri "$ReleaseBase/v$Version/$binaryName" -OutFile $stage
        } catch {
            throw [System.InvalidOperationException]::new("Failed to download $binaryName for v${Version}: $($_.Exception.Message)")
        }
        if ($env:DECEPTICON_SKIP_VERIFY -ne '1') {
            $sumsUrl = "$ReleaseBase/v$Version/checksums.txt"
            try {
                Invoke-WebRequest -UseBasicParsing -Uri $sumsUrl -OutFile $sumsPath
            } catch {
                throw [System.InvalidOperationException]::new("Failed to download checksums.txt for v${Version}: $($_.Exception.Message) (url: $sumsUrl). Check network or proxy access to GitHub and re-run; verification stays enabled.")
            }
            Assert-AssetSignature 'checksums.txt' $sumsPath $Version
            $expected = $null
            foreach ($line in Get-Content -LiteralPath $sumsPath) {
                $p = @($line -split '\s+', 2 | Where-Object { $_ })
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
    $secrets = @('LITELLM_MASTER_KEY', 'LITELLM_SALT_KEY', 'POSTGRES_PASSWORD', 'NEO4J_PASSWORD', 'BHCE_POSTGRES_PASSWORD', 'BHCE_NEO4J_PASSWORD', 'BHCE_DEFAULT_ADMIN_PASSWORD', 'BHCE_JWT_SIGNING_KEY')
    $previous = @{}
    try {
        foreach ($key in $secrets) {
            $previous[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
            [Environment]::SetEnvironmentVariable($key, 'decepticon-render-only-placeholder', 'Process')
        }
        docker compose --profile cli pull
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

    Write-Info "Installing Decepticon $version  (windows/$arch)"
    Write-Info "Directory: $installDir"
    Write-Host ''

    New-Item -ItemType Directory -Force -Path $installDir, $binDir, (Join-Path $installDir 'config'), (Join-Path $installDir 'workspace') | Out-Null

    # ── Config files (pinned to the release tag) ─────────────────────
    $rawBase = "https://raw.githubusercontent.com/$Repo/v$version"
    Write-Info 'Downloading configuration files...'
    Invoke-WebRequest -UseBasicParsing -Uri "$rawBase/docker-compose.yml" -OutFile (Join-Path $installDir 'docker-compose.yml')
    Invoke-WebRequest -UseBasicParsing -Uri "$rawBase/.env.example"       -OutFile (Join-Path $installDir '.env.example')
    Invoke-WebRequest -UseBasicParsing -Uri "$rawBase/config/litellm.yaml" -OutFile (Join-Path $installDir 'config\litellm.yaml')

    # Verify config files against the release-pinned manifest.
    if ($env:DECEPTICON_SKIP_VERIFY -ne '1') {
        $manifestPath = Join-Path $installDir '.config-checksums.txt'
        $manifestUrl = "$ReleaseBase/v$version/config-checksums.txt"
        try {
            Invoke-WebRequest -UseBasicParsing -Uri $manifestUrl -OutFile $manifestPath
        } catch {
            Write-Err "Failed to download config-checksums.txt for v$version (pre-1.0.27 release?)."
            Write-Err "  url: $manifestUrl"
            Write-Err "  reason: $($_.Exception.Message)"
            Write-Err 'Install a newer release or set DECEPTICON_SKIP_VERIFY=1 to opt out.'
            exit 1
        }
        Assert-AssetSignature 'config-checksums.txt' $manifestPath $version
        Write-Info 'Verifying configuration files against release manifest...'
        foreach ($line in Get-Content -LiteralPath $manifestPath) {
            $parts = @($line -split '\s+', 2 | Where-Object { $_ })
            if ($parts.Count -ne 2) { continue }
            $target = Join-Path $installDir ($parts[1].Trim())
            if (Test-Path $target) { Assert-Sha256 $target $parts[0].Trim() $parts[1].Trim() }
        }
        Remove-Item $manifestPath -ErrorAction SilentlyContinue
    }
    Write-Success 'Configuration files downloaded.'

    # ── Launcher binary ──────────────────────────────────────────────
    try {
        Install-LauncherBinary $version $arch $installDir $binDir
    } catch {
        Write-Err $_.Exception.Message
        exit 1
    }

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
            Write-Warn 'Warning: failed to pull some images - run "decepticon update" later.'
        } finally {
            Pop-Location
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
