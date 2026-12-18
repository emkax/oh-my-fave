# Low-TBW Cargo build settings for Windows development.
# Usage (PowerShell): . .\scripts\low-disk-cargo-env.ps1
# Disables incremental caches and debug info to minimize SSD write amplification.

$env:PATH = "$env:USERPROFILE\.cargo\bin;C:\msys64\mingw64\bin;$env:PATH"
$env:CARGO_INCREMENTAL = "0"
$env:CARGO_PROFILE_DEV_DEBUG = "0"
$env:CARGO_PROFILE_TEST_DEBUG = "0"

Write-Host "Configured low-TBW Cargo env (CARGO_INCREMENTAL=0, DEBUG=0). Target specific crates (-p harness-agent / -p harness-cli) instead of --workspace when iterating."
