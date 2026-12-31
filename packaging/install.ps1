<#
.SYNOPSIS
    Bootstrap installer for prebuilt gregg/greggd binaries on Windows.

.DESCRIPTION
    Binary-first, Cargo fallback second. Detects the current Windows
    architecture, downloads the matching GitHub Release asset for the pinned
    or latest version, verifies SHA-256 and candidate version, then installs
    to %ProgramFiles%\Gregg when Administrator or to %LOCALAPPDATA%\Gregg
    otherwise. Existing %ProgramData%\gregg\greggd.toml is preserved.

    If no matching asset exists (HTTP 404 or intentionally source-only host
    such as ARM64/ARMv7) and Cargo is available, falls back to
    `cargo install`.

.PARAMETER Component
    Which binary to install: Gregg (client), Greggd (daemon), or Both.

.PARAMETER Version
    Pinned version X.Y.Z (with or without leading v). When omitted, the
    latest release is used via releases/latest/download.

.EXAMPLE
    irm https://github.com/eggstack/gregg/releases/latest/download/install.ps1 | iex
    .\install.ps1 -Component Gregg
    .\install.ps1 -Component Greggd -Version 1.0.11
    .\install.ps1 -Component Both -Version v1.0.11
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet("Gregg", "Greggd", "Both", "gregg", "greggd", "both")]
    [string]$Component = "Gregg",

    [string]$Version
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# ── Normalize component ────────────────────────────────────────────────────

$Component = $Component.ToLower()
switch ($Component) {
    "gregg"  { $ComponentNorm = "gregg" }
    "greggd" { $ComponentNorm = "greggd" }
    "both"   { $ComponentNorm = "both" }
    default  { throw "Unknown component: $Component" }
}

# ── Version handling ───────────────────────────────────────────────────────

$StrippedVersion = ""
$Tag = ""
if ($Version) {
    $StrippedVersion = $Version.Trim()
    if ($StrippedVersion.StartsWith("v")) { $StrippedVersion = $StrippedVersion.Substring(1) }
    if ($StrippedVersion -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') {
        # Strict stable SemVer only: the shared `validate_candidate`
        # contract requires an exact "X.Y.Z" candidate version, so a
        # prerelease or build suffix would fail late (after download and
        # staging) instead of at argument parse.
        throw "Version must be X.Y.Z (got '$Version')"
    }
    $Tag = "v$StrippedVersion"
}

# ── Host mapping ───────────────────────────────────────────────────────────

$Repo = "eggstack/gregg"
$BaseUrl = "https://github.com/$Repo/releases"

$Arch = $env:PROCESSOR_ARCHITECTURE
if (-not $Arch) { $Arch = "unknown" }

$Target = $null
$SupportedBinary = $false

# Only x86_64 is published in this phase; ARM64/ARMv7 are source-only.
if ($Arch -eq "AMD64") {
    # Confirm 64-bit OS (defense in depth; PROCESSOR_ARCHITECTURE AMD64 already implies it)
    $Is64BitOS = [Environment]::Is64BitOperatingSystem
    if ($Is64BitOS) {
        $Target = "x86_64-pc-windows-msvc"
        $SupportedBinary = $true
    } else {
        $Target = $null
        $SupportedBinary = $false
    }
} elseif ($Arch -eq "ARM64") {
    $Target = "aarch64-pc-windows-msvc"
    $SupportedBinary = $false
} else {
    $Target = $null
    $SupportedBinary = $false
}

$TargetLabel = if ($Target) { $Target } else { 'unknown' }
$TagLabel = if ($Tag) { $Tag } else { 'latest' }

Write-Host "Detected: ARCH=$Arch TARGET=$TargetLabel component=$ComponentNorm $TagLabel"

# ── Privilege / destination ────────────────────────────────────────────────

$IsAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

function Get-DestDir {
    param([string]$Program, [bool]$IsAdmin)
    if ($Program -eq "greggd" -and $IsAdmin) {
        return (Join-Path $env:ProgramFiles "Gregg")
    }
    if ($Program -eq "gregg" -and $IsAdmin) {
        # Installing gregg system-wide when explicitly privileged is acceptable
        return (Join-Path $env:ProgramFiles "Gregg")
    }
    # User-local fallback
    $local = $env:LOCALAPPDATA
    if (-not $local) { $local = Join-Path $env:USERPROFILE "AppData\Local" }
    return (Join-Path $local "Gregg")
}

# ── Helpers ────────────────────────────────────────────────────────────────

function Test-OnPath {
    param([string]$Dir)
    $pathEntries = $env:PATH -split ';'
    foreach ($e in $pathEntries) {
        if ($e.TrimEnd('\') -eq $Dir.TrimEnd('\')) { return $true }
    }
    return $false
}

function Get-ExistingVersion {
    param([string]$DestPath)
    if (-not (Test-Path -LiteralPath $DestPath -PathType Leaf)) { return "" }
    try {
        $out = & $DestPath version 2>$null
        if ($LASTEXITCODE -eq 0 -and $out) { return "$out".Trim() }
    } catch {
        # Unrunnable destination: not an identified Gregg component.
    }
    return ""
}

function Get-DestinationClassification {
    param([string]$DestPath, [string]$Program)
    if (-not (Test-Path -LiteralPath $DestPath)) { return "absent" }
    $existing = Get-ExistingVersion -DestPath $DestPath
    if ($existing.StartsWith("$Program ")) { return "replace" }
    return "foreign"
}

function Install-VerifiedCandidate {
    param(
        [string]$Program,
        [string]$Candidate,
        [string]$DestPath,
        [string]$DestDir,
        [string]$Scope,
        [string]$ExistingVersion
    )

    $clientDaemonWasStopped = $false
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    if ($Program -eq "greggd") {
        $ProgramDataDir = Join-Path $env:ProgramData "gregg"
        $DefaultConfigPath = Join-Path $ProgramDataDir "greggd.toml"
        if (-not (Test-Path $ProgramDataDir)) {
            New-Item -ItemType Directory -Path $ProgramDataDir -Force | Out-Null
        }
        if (-not (Test-Path $DefaultConfigPath)) {
            $DefaultConfig = @"
name = "greggd"
host = "0.0.0.0"
port = 11310
sample_interval_ms = 1000
stale_after_ms = 10000
"@
            [System.IO.File]::WriteAllText($DefaultConfigPath, $DefaultConfig)
            Write-Host "Created default config: $DefaultConfigPath"
        } else {
            Write-Host "Existing config preserved: $DefaultConfigPath"
        }
    }

    $serviceWasRunning = $false
    try {
        if ($Program -eq "greggd" -and $IsAdmin) {
            $svc = Get-Service -Name greggd -ErrorAction SilentlyContinue
            if ($svc -and $svc.Status -eq 'Running') {
                Write-Host "Stopping existing greggd service..."
                $serviceWasRunning = $true
                Stop-Service -Name greggd -Force -ErrorAction SilentlyContinue
                try {
                    $svc.WaitForStatus("Stopped", (New-TimeSpan -Seconds 30)) | Out-Null
                } catch {
                    throw "greggd did not reach Stopped within 30s; aborting install: $($_.Exception.Message)"
                }
            }
        }
        # A detached client daemon maps this executable on Windows, so stop
        # the positively identified daemon from the existing image before
        # replacing the path, then relaunch it from the new image after the
        # copy. This applies to Administrator same-scope replacements too: the
        # running image still locks gregg.exe even though registration stays
        # user-local.
        if ($Program -eq "gregg" -and $Scope -eq "replace" -and (Test-Path -LiteralPath $DestPath -PathType Leaf)) {
            & $DestPath daemon status *> $null
            $clientDaemonStatus = $LASTEXITCODE
            if ($clientDaemonStatus -eq 0) {
                & $DestPath daemon stop
                if ($LASTEXITCODE -ne 0) {
                    throw "client-daemon stop was not confirmed; binary not replaced. Retry: `"$DestPath`" daemon stop"
                }
                $clientDaemonWasStopped = $true
            } elseif ($clientDaemonStatus -ne 4 -and $clientDaemonStatus -ne 3) {
                throw "could not determine whether the client daemon is running (daemon status exited $clientDaemonStatus); binary not replaced. Retry: `"$DestPath`" daemon status"
            }
        }

        try {
            Copy-Item -Path $Candidate -Destination $DestPath -Force
        } catch {
            if ($clientDaemonWasStopped) {
                & $DestPath daemon restart
                if ($LASTEXITCODE -ne 0) {
                    Write-Warning "binary replacement failed and the previous client daemon could not be restarted. Retry: `"$DestPath`" daemon restart"
                }
            }
            throw
        }
        if ($Scope -eq "replace") {
            $NewVersion = Get-ExistingVersion -DestPath $DestPath
            Write-Host "Updated $Program at $DestPath ($ExistingVersion -> $NewVersion)"
        } else {
            Write-Host "Installed $Program to $DestPath"
        }

        if ($Program -eq "greggd" -and $IsAdmin) {
            $InstalledExe = $DestPath
            $ProgramDataDir = Join-Path $env:ProgramData "gregg"
            $DefaultConfigPath = Join-Path $ProgramDataDir "greggd.toml"
            $ImagePath = "`"$InstalledExe`" service --config `"$DefaultConfigPath`""
            $svc = Get-Service -Name greggd -ErrorAction SilentlyContinue
            if ($svc) {
                Write-Host "Updating service registration..."
                sc.exe config greggd binPath= $ImagePath start= auto | Out-Null
                if ($LASTEXITCODE -ne 0) { throw "sc.exe config failed" }
            } else {
                Write-Host "Registering service..."
                sc.exe create greggd binPath= $ImagePath start= auto DisplayName= "Gregg Metrics Daemon" | Out-Null
                if ($LASTEXITCODE -ne 0) { throw "sc.exe create failed" }
            }
            sc.exe config greggd obj= "NT AUTHORITY\LocalService" | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "sc.exe config obj= failed" }
            sc.exe failure greggd reset= 86400 actions= restart/60000/restart/60000/restart/60000 | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "sc.exe failure failed" }
            Write-Host "Starting service..."
            Start-Service -Name greggd -ErrorAction SilentlyContinue
            $svc2 = Get-Service -Name greggd
            try {
                $svc2.WaitForStatus("Running", (New-TimeSpan -Seconds 30)) | Out-Null
            } catch {
                throw "greggd did not reach Running within 30s; service installed but not running: $($_.Exception.Message)"
            }
            Write-Host "Service running"
            Write-Host "Service: greggd (Gregg Metrics Daemon) Automatic, LocalService"
        } elseif ($Program -eq "greggd" -and -not $IsAdmin) {
            Write-Host "note: greggd installed to $DestDir\$Program.exe (user-local)." -ForegroundColor Yellow
            Write-Host "For a system service, rerun as Administrator:" -ForegroundColor Yellow
            if ($Tag) {
                Write-Host "  irm https://github.com/$Repo/releases/download/$Tag/install.ps1 | iex  # then -Component Greggd" -ForegroundColor Yellow
            } else {
                Write-Host "  irm https://github.com/$Repo/releases/latest/download/install.ps1 | iex  # then -Component Greggd" -ForegroundColor Yellow
            }
            Write-Host "No service was registered; rerun as Administrator to register the greggd service." -ForegroundColor Yellow
        }

        if (-not (Test-OnPath $DestDir)) {
            Write-Host "note: $DestDir is not in PATH; add it to your PATH or use the full path." -ForegroundColor Yellow
        }
        return $clientDaemonWasStopped
    } catch {
        $installFailure = $_
        # Any failure after stopping the service must not leave a previously
        # running greggd stopped; restore it before rethrowing the original error.
        if ($serviceWasRunning) {
            try {
                $restoreSvc = Get-Service -Name greggd -ErrorAction Stop
                if ($restoreSvc.Status -ne 'Running') {
                    if ($restoreSvc.Status -eq 'Stopped') {
                        Start-Service -Name greggd -ErrorAction Stop
                        $restoreSvc = Get-Service -Name greggd -ErrorAction Stop
                    }
                    if ($restoreSvc.Status -ne 'Running') {
                        $restoreSvc.WaitForStatus("Running", (New-TimeSpan -Seconds 30)) | Out-Null
                    }
                    Write-Host "Restored previously running greggd service."
                }
            } catch {
                Write-Warning "install failed after stopping the previously running greggd service, and the service could not be restarted: $($_.Exception.Message)"
                Write-Warning "Retry: Start-Service -Name greggd"
            }
        }
        throw $installFailure
    }
}

function Invoke-CargoFallback {
    param(
        [string]$Program,
        [string]$Scope,
        [string]$ExistingVersion
    )

    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo) {
        Write-Error "No prebuilt $Program asset for $TargetLabel ($Arch) and Cargo is not installed."
        Write-Error "Install Rust 1.89+ from https://rustup.rs, then rerun:"
        if ($StrippedVersion) {
            Write-Error "  cargo install $Program --version `"=$StrippedVersion`" --locked"
        } else {
            Write-Error "  cargo install $Program --locked"
        }
        Write-Error "Or download a matching asset manually from https://github.com/$Repo/releases"
        if ($Target -eq "aarch64-pc-windows-msvc") {
            Write-Error "Windows ARM64 is source-build only in this phase."
        }
        throw "Cargo not available for fallback"
    }

    # Build into an owner-private staging root so the bootstrap installer
    # (not Cargo metadata) owns the final destination. The staging root is
    # removed afterwards; no Cargo install root persists beside the binary.
    $StageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("gregg-cargo-" + [System.IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $StageRoot -Force | Out-Null
    try {
        $CargoRoot = Join-Path $StageRoot "cargo-root"
        $cargoArgs = @("install", "--locked")
        if ($StrippedVersion) {
            $cargoArgs += @("--version", "=$StrippedVersion")
        }
        # Start-Process joins ArgumentList with spaces without quoting elements,
        # so a staging root containing spaces must carry its own quotes.
        $cargoArgs += @("--root", "`"$CargoRoot`"", $Program)

        Write-Host "No prebuilt $Program asset for $TargetLabel; building from source (staged): cargo $($cargoArgs -join ' ')"
        $proc = Start-Process -FilePath "cargo" -ArgumentList $cargoArgs -NoNewWindow -Wait -PassThru
        if ($proc.ExitCode -ne 0) { throw "Cargo fallback failed for $Program (exit $($proc.ExitCode))" }

        $Staged = Join-Path $CargoRoot "bin\$Program.exe"
        if (-not (Test-Path -LiteralPath $Staged -PathType Leaf)) {
            throw "cargo install succeeded but $Staged not found"
        }

        # Verify staged candidate before installing to the destination.
        $out = & $Staged version 2>&1
        if ($LASTEXITCODE -ne 0) { throw "staged $Program failed version check: $out" }
        if (-not ("$out".StartsWith("$Program "))) { throw "staged version output does not start with '$Program ': $out" }
        $verPart = ("$out" -split ' ')[1]
        if ("$out" -ne "$Program $verPart") { throw "staged version output has extra content: $out" }
        if ($verPart -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw "staged version is not MAJOR.MINOR.PATCH: $out" }
        if ($StrippedVersion -and $verPart -ne $StrippedVersion) { throw "staged version $verPart != requested $StrippedVersion" }
        Write-Host "Verified candidate: $out"

        $DestDir = Get-DestDir -Program $Program -IsAdmin $IsAdmin
        $DestPath = Join-Path $DestDir "$Program.exe"
        $clientDaemonWasStopped = Install-VerifiedCandidate -Program $Program -Candidate $Staged -DestPath $DestPath -DestDir $DestDir -Scope $Scope -ExistingVersion $ExistingVersion
        if ($Program -eq "gregg") {
            # Staged Cargo and prebuilt candidates share this finalization path;
            # without the transition a same-scope replacement registered a
            # startup entry for the new image while the old daemon kept running.
            Transition-UserLocalClientd -DestPath $DestPath -Scope $Scope -StoppedBeforeCopy $clientDaemonWasStopped
            Register-UserLocalClientdStartup -DestPath $DestPath -IsAdmin $IsAdmin
        }
    } finally {
        if (Test-Path -LiteralPath $StageRoot) {
            Remove-Item -LiteralPath $StageRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

}

<#
.SYNOPSIS
Plan 165: register the client daemon's current-user startup entry.

.DESCRIPTION
Runs only for a non-Administrator `gregg` install. An Administrator install
registers nothing: choosing which human a shared binary should watch on their
behalf would be guessing, and root must never end up owning a client daemon
that reads one user's config. Each user gets lazy activation on their first
`gregg` plus their own `gregg daemon startup install`.

A registration failure is never fatal. The binary is already installed and
verified, and bare `gregg` starts the daemon on demand whether or not a
manager entry exists, so the only honest response is a warning plus the exact
command to run.
#>
function Register-UserLocalClientdStartup {
    param([string]$DestPath, [bool]$IsAdmin)

    if ($IsAdmin) { return }
    if (-not $DestPath) { return }
    try {
        & $DestPath daemon startup install
        if ($LASTEXITCODE -ne 0) {
            throw "client-daemon startup registration exited $LASTEXITCODE"
        }
    } catch {
        Write-Host ""
        Write-Warning "gregg was installed, but its client-daemon startup entry was not registered."
        Write-Warning "Nothing is broken: 'gregg' starts the daemon on demand. To keep it running"
        Write-Warning "without a TUI open, run:"
        Write-Warning "  $DestPath daemon startup instructions"
    }
}

function Transition-UserLocalClientd {
    param([string]$DestPath, [string]$Scope, [bool]$StoppedBeforeCopy)

    if ($Scope -ne "replace") { return }
    if (-not $DestPath) { return }

    if ($StoppedBeforeCopy) {
        & $DestPath daemon restart
        if ($LASTEXITCODE -ne 0) {
            throw "binary updated; client-daemon transition failed: restart did not complete. Retry: `"$DestPath`" daemon restart"
        }
        return
    }

    & $DestPath daemon status *> $null
    $clientDaemonStatus = $LASTEXITCODE
    if ($clientDaemonStatus -eq 4 -or $clientDaemonStatus -eq 3) { return }
    if ($clientDaemonStatus -ne 0) {
        throw "binary updated; client-daemon transition failed: could not determine whether the client daemon is running (daemon status exited $clientDaemonStatus). Retry: `"$DestPath`" daemon status"
    }
    & $DestPath daemon stop
    if ($LASTEXITCODE -ne 0) {
        throw "binary updated; client-daemon transition failed: stop was not confirmed. Retry: `"$DestPath`" daemon stop && `"$DestPath`" daemon restart"
    }
    & $DestPath daemon restart
    if ($LASTEXITCODE -ne 0) {
        throw "binary updated; client-daemon transition failed: restart did not complete. Retry: `"$DestPath`" daemon restart"
    }
}

function Install-Program {
    param([string]$Program)

    $DestDir = Get-DestDir -Program $Program -IsAdmin $IsAdmin
    $DestPath = Join-Path $DestDir "$Program.exe"

    # Same-scope contract: rerunning at the same scope replaces that scope's
    # component. Classify before any download; a foreign executable at the
    # canonical path is never silently treated as a Gregg upgrade.
    $Scope = Get-DestinationClassification -DestPath $DestPath -Program $Program
    if ($Scope -eq "foreign") {
        $existing = Get-ExistingVersion -DestPath $DestPath
        throw "error: $DestPath exists but does not identify as '$Program' via '$Program version' (got: '$existing'). Refusing to overwrite an unrelated executable. Remove or rename it manually, then rerun."
    }
    $ExistingVersion = ""
    if ($Scope -eq "replace") {
        $ExistingVersion = Get-ExistingVersion -DestPath $DestPath
        Write-Host "Found existing $ExistingVersion at $DestPath; this rerun will replace it in place (same scope)."
    }

    # Source-only hosts go directly to Cargo fallback
    if (-not $Target -or -not $SupportedBinary) {
        Write-Host "Host $Arch ($TargetLabel) has no prebuilt $Program asset; trying Cargo fallback..."
        Invoke-CargoFallback -Program $Program -Scope $Scope -ExistingVersion $ExistingVersion
        return
    }

    $Asset = "$Program-$Target.exe"
    if ($Tag) {
        $Url = "$BaseUrl/download/$Tag/$Asset"
    } else {
        $Url = "$BaseUrl/latest/download/$Asset"
    }
    $ShaUrl = "$Url.sha256"

    if ($Url -notlike "https://github.com/$Repo/releases/*") {
        throw "constructed URL is not under expected repo: $Url"
    }

    $Tmp = Join-Path $env:TEMP ("gregg-install-" + [System.IO.Path]::GetRandomFileName() + "-$Program")
    New-Item -ItemType Directory -Path $Tmp -Force | Out-Null
    try {
        $Candidate = Join-Path $Tmp $Asset
        $ShaFile = Join-Path $Tmp "$Asset.sha256"

        Write-Host "Downloading $Program from $Url ..."
        $downloadSucceeded = $true
        $httpCode = ""
        try {
            Invoke-WebRequest -Uri $Url -OutFile $Candidate -UseBasicParsing -TimeoutSec 100 -ErrorAction Stop
            # Bound the staged asset (64 MiB, matching the Rust updater and
            # install.sh --max-filesize) before any checksum/exec step.
            $assetLen = (Get-Item -LiteralPath $Candidate).Length
            if ($assetLen -gt 67108864) {
                Remove-Item -LiteralPath $Candidate -Force -ErrorAction SilentlyContinue
                throw "downloaded asset is $assetLen bytes, exceeding the 67108864 byte maximum"
            }
        } catch {
            $downloadSucceeded = $false
            # Capture the original download failure before the nested HEAD
            # probe overwrites $_ in its own catch block.
            $downloadError = $_
            # Try to extract HTTP status
            $resp = $downloadError.Exception.Response
            if ($resp -and $resp.StatusCode) {
                $httpCode = [int]$resp.StatusCode
            } else {
                # Fallback: probe with a HEAD
                try {
                    $probe = Invoke-WebRequest -Uri $Url -Method Head -UseBasicParsing -TimeoutSec 15 -ErrorAction Stop
                    $httpCode = $probe.StatusCode
                } catch {
                    if ($_.Exception.Response) { $httpCode = [int]$_.Exception.Response.StatusCode } else { $httpCode = "000" }
                }
            }
            if ($httpCode -eq 404) {
                Write-Host "No prebuilt $Program asset at $Url (HTTP 404); trying Cargo fallback..."
                Invoke-CargoFallback -Program $Program -Scope $Scope -ExistingVersion $ExistingVersion
                return
            } else {
                throw "failed to download $Asset from $Url (HTTP $httpCode): $($downloadError.Exception.Message)"
            }
        }

        if (-not $downloadSucceeded) { return }

        Write-Host "Downloading checksum $ShaUrl ..."
        try {
            Invoke-WebRequest -Uri $ShaUrl -OutFile $ShaFile -UseBasicParsing -TimeoutSec 30 -ErrorAction Stop
            # A legitimate .sha256 is under 200 bytes; 4 KiB bounds a
            # compromised mirror before the file is read.
            $shaLen = (Get-Item -LiteralPath $ShaFile).Length
            if ($shaLen -gt 4096) {
                Remove-Item -LiteralPath $ShaFile -Force -ErrorAction SilentlyContinue
                throw "checksum file is $shaLen bytes, exceeding the 4096 byte maximum"
            }
        } catch {
            throw "failed to download checksum for $Asset from $ShaUrl : $($_.Exception.Message)"
        }

        # Verify SHA-256 before execution (lowercase + 64 hex digits,
        # matching the Rust updater contract). Guard null/whitespace content
        # before indexing so an empty checksum file gets the clean diagnostic
        # instead of a PowerShell indexing failure.
        $ShaRaw = Get-Content -LiteralPath $ShaFile -Raw
        $ShaParts = @()
        if ($null -ne $ShaRaw) {
            $ShaParts = @($ShaRaw -split '\s+' | Where-Object { $_ -ne '' })
        }
        $Expected = if ($ShaParts.Count -gt 0) { $ShaParts[0].Trim().ToLower() } else { "" }
        if (-not $Expected -or $Expected -notmatch '^[0-9a-f]{64}$') {
            throw "checksum file is empty or malformed: $ShaFile"
        }
        $Actual = (Get-FileHash -Algorithm SHA256 -Path $Candidate).Hash.ToLower()
        if ($Expected -ne $Actual) {
            Write-Error "expected: $Expected"
            Write-Error "actual:   $Actual"
            throw "SHA-256 mismatch for $Asset"
        }
        Write-Host "Checksum OK: $Actual"

        # Verify candidate version before install: exact "<program> X.Y.Z",
        # matching the Rust updater contract (no extra fields, no
        # surrounding whitespace beyond the single separator).
        $out = & $Candidate version 2>&1
        if ($LASTEXITCODE -ne 0) { throw "candidate $Program failed 'version' check: $out" }
        if (-not $out.StartsWith("$Program ")) { throw "candidate version output does not start with '$Program ': $out" }
        $verPart = ($out -split ' ')[1]
        if ("$out" -ne "$Program $verPart") { throw "candidate version output has extra content: $out" }
        if ($verPart -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { throw "candidate version is not MAJOR.MINOR.PATCH: $out" }
        if ($StrippedVersion -and $verPart -ne $StrippedVersion) { throw "candidate version $verPart != requested $StrippedVersion (output: $out)" }
        Write-Host "Verified candidate: $out"

        # Do not install an unverified partial download — verification done.
        # Prebuilt and staged-Cargo candidates share the same replacement and
        # daemon post-install finalization path.
        $clientDaemonWasStopped = Install-VerifiedCandidate -Program $Program -Candidate $Candidate -DestPath $DestPath -DestDir $DestDir -Scope $Scope -ExistingVersion $ExistingVersion
        # Plan 165: the client daemon runs from this very executable, so a
        # same-scope replacement transitions the identified daemon before a
        # startup entry is registered that would otherwise still point at the
        # old image.
        if ($Program -eq "gregg") {
            Transition-UserLocalClientd -DestPath $DestPath -Scope $Scope -StoppedBeforeCopy $clientDaemonWasStopped
            Register-UserLocalClientdStartup -DestPath $DestPath -IsAdmin $IsAdmin
        }
    } finally {
        if (Test-Path $Tmp) { Remove-Item -LiteralPath $Tmp -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

# ── Main ───────────────────────────────────────────────────────────────────

switch ($ComponentNorm) {
    "gregg"  { Install-Program -Program "gregg" }
    "greggd" { Install-Program -Program "greggd" }
    "both"   {
        Install-Program -Program "gregg"
        Install-Program -Program "greggd"
    }
}

Write-Host "Done. Installed $ComponentNorm."
if ($ComponentNorm -eq "both" -or $ComponentNorm -eq "gregg") {
    $dest = Get-DestDir -Program "gregg" -IsAdmin $IsAdmin
    $p = Join-Path $dest "gregg.exe"
    if (Test-Path $p) { $v = & $p version 2>&1; Write-Host "  $p version => $v" }
}
if ($ComponentNorm -eq "both" -or $ComponentNorm -eq "greggd") {
    $dest = Get-DestDir -Program "greggd" -IsAdmin $IsAdmin
    $p = Join-Path $dest "greggd.exe"
    if (Test-Path $p) { $v = & $p version 2>&1; Write-Host "  $p version => $v" }
}
