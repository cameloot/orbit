# Run from any directory on Windows with the Rust toolchain and MSVC installed.
# Formatting is opt-in; by default this script only checks/builds the project.
param(
    [switch]$Format,
    [switch]$SkipRelease
)

$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

function Invoke-Cargo {
    param([string[]]$CargoArgs)
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) { throw "Cargo failed (exit code $LASTEXITCODE)" }
}

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'Cargo was not found. Install the Rust toolchain and Windows MSVC build tools first.'
}

if ($Format) {
    Invoke-Cargo @('fmt', '--all')
}

Invoke-Cargo @('fmt', '--all', '--', '--check')
Invoke-Cargo @('clippy', '--workspace', '--all-targets', '--locked', '--', '-D', 'warnings')
Invoke-Cargo @('test', '--workspace', '--locked')

if (-not $SkipRelease) {
    Invoke-Cargo @('build', '-p', 'orbit-desktop', '--release', '--locked')
}

Write-Host 'Orbit validation completed successfully.' -ForegroundColor Green
