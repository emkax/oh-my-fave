<#
.SYNOPSIS
    Verifies or installs the pinned Pi Coding Agent runtime (@earendil-works/pi-coding-agent@0.85.1).
#>
[CmdletBinding()]
param(
    [switch]$Install
)

$ErrorActionPreference = "Stop"
$PinnedPkg = "@earendil-works/pi-coding-agent"
$PinnedVersion = "0.85.1"

function Get-InstalledPiVersion {
    $piCmd = Get-Command pi -ErrorAction SilentlyContinue
    if (-not $piCmd) {
        return $null
    }
    $ver = (& pi --version 2>$null | Out-String).Trim()
    return $ver
}

$nodeCmd = Get-Command node -ErrorAction SilentlyContinue
if (-not $nodeCmd) {
    Write-Error "Node.js (>= 22.19.0) is required but was not found on PATH."
    exit 1
}

$nodeVersion = (& node --version).Trim()
Write-Output "Detected Node.js: $nodeVersion"

$current = Get-InstalledPiVersion
if ($current -eq $PinnedVersion) {
    Write-Output "Verified pinned Pi runtime: $PinnedPkg@$current"
    exit 0
}

if (-not $Install) {
    if ($current) {
        Write-Error "Pi version mismatch: found '$current', expected '$PinnedVersion'. Re-run with -Install to pin."
    } else {
        Write-Error "Pi CLI not found. Re-run with -Install to install $PinnedPkg@$PinnedVersion."
    }
    exit 1
}

Write-Output "Installing pinned $PinnedPkg@$PinnedVersion..."
& npm install -g --ignore-scripts "$PinnedPkg@$PinnedVersion"
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$after = Get-InstalledPiVersion
if ($after -ne $PinnedVersion) {
    Write-Error "Verification failed after install: found '$after', expected '$PinnedVersion'."
    exit 1
}

Write-Output "Successfully installed and verified $PinnedPkg@$after"
