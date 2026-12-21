# Refines an already imported 0.26.0 checkout; Git history and local keys stay intact.
# Run from the Git checkout's root, with -SourceRoot pointing at the extracted ZIP's orbit folder.
param(
    [Parameter(Mandatory=$true)]
    [string]$SourceRoot
)
$ErrorActionPreference = 'Stop'
$src = (Resolve-Path -LiteralPath $SourceRoot).Path
$root = (& git rev-parse --show-toplevel)
if ($LASTEXITCODE -ne 0 -or -not $root) { throw 'Open PowerShell in the Orbit Git checkout.' }
$root = (Resolve-Path -LiteralPath $root).Path
if ((Get-Location).ProviderPath -ne $root -or $src -eq $root) { throw 'Run at the Git root with a separate source folder.' }
function Get-OrbitVersion([string]$path) {
    $match = Select-String -LiteralPath (Join-Path $path 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $match) { throw "Cargo.toml version not found: $path" }
    return $match.Matches[0].Groups[1].Value
}
if ((Get-OrbitVersion $root) -ne '0.26.0' -or (Get-OrbitVersion $src) -ne '0.26.0') {
    throw 'This refinement requires the original 0.26.0 checkout; use update-github.ps1 for 0.25.0.'
}
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Install Rust and Windows MSVC build tools first.' }
# Compare the files about to be overwritten against the first 0.26.0 ZIP.
$baseline = [ordered]@{
    'NOVO_0.26.0.md' = '1E67B045E1990AD80685944EE81366DB1EC884FBE68C796E3E6BA3DF448D2BDB'
    'app/orbit-desktop/src/app.rs' = 'F8FE5AE05624FFFB57B2EA8CD92BC633E8A4C87CDCE054D63502D43DFB2BB618'
    'app/orbit-desktop/src/connect.rs' = '97FAF651F8D75E52B8E1EBF9D9CAB3271A3472B1D0D0FD11C7B508EEE748167F'
    'app/orbit-desktop/src/room.rs' = 'BF87788BC3C0CA625D6AE4A170393C857FEFB9F5ECDFA28300C49632E01BD2D8'
    'app/orbit-desktop/translations/en/LC_MESSAGES/orbit-desktop.po' = '3CE8CAA02E4979D3BC6BBB156720468F844F48A5A1997F74E7CA54CE607E6962'
    'app/orbit-desktop/ui/app.slint' = '4C3B89AF75A2DF1AD56A8496C5E9AC4F5463AD5A15806E0A5E19E4372F0E0B47'
    'app/orbit-desktop/ui/screens/help.slint' = '814D2533BF67155C7E77C7444E537BE93CD685699FA738F74CE3052FB5BFC551'
    'app/orbit-desktop/ui/screens/room.slint' = '5A309F76D14BACA927F27C299117A6B9AE54899AA420B8CD58C3C83E1E35FF4E'
    'app/orbit-desktop/ui/screens/settings.slint' = '091D7C8C94B1D4847F886F4E103F3B5FD1A4C7A7BDF65AE432AC21936E9CB347'
    'app/orbit-desktop/ui/state.slint' = 'DA9CBA8C2B688C1131C27083B291B46C63ADD94255FB1516C376062FE7BA3771'
    'app/orbit-desktop/ui/widgets/connect.slint' = 'CF88DE95C0BC79742F0E2DCA902C3005476A4FAB8BE7DED79B51E006B714FD86'
    'app/orbit-desktop/ui/widgets/icon.slint' = 'E1EC5526275F2F076AF7C20632E6642E00C2B4C8DDD2D4CADDFF2F73892CA220'
    'app/orbit-desktop/ui/widgets/region.slint' = '00FCDA2DB0F9A57F2E4FAC3887292A68C8AF1DADC2C3EF21802906F165001091'
    'scripts/apply-refinement.ps1' = ''
}
$changed = @()
foreach ($rel in $baseline.Keys) {
    $from = Join-Path $src $rel
    $to = Join-Path $root $rel
    if (-not (Test-Path -LiteralPath $from -PathType Leaf)) { throw "Missing source file: $rel" }
    if (Test-Path -LiteralPath $to -PathType Leaf) {
        $h = (Get-FileHash -LiteralPath $to -Algorithm SHA256).Hash
        if ($h -ne $baseline[$rel] -and $h -ne (Get-FileHash -LiteralPath $from -Algorithm SHA256).Hash) { $changed += $rel }
    } elseif ($baseline[$rel] -ne '') {
        $changed += $rel
    }
}
if ($changed.Count -gt 0) {
    Write-Warning 'Some affected files differ from the first 0.26.0 ZIP (including formatting or local fixes):'
    $changed | ForEach-Object { Write-Host "  $_" }
    if ((Read-Host 'Back up and replace these files? Type YES to proceed') -cne 'YES') { throw 'Cancelled; no files changed.' }
}
$backup = Join-Path $env:TEMP ('orbit-0.26.0-refinement-backup-' + [guid]::NewGuid())
foreach ($rel in $baseline.Keys) {
    $to = Join-Path $root $rel
    if (Test-Path -LiteralPath $to -PathType Leaf) {
        $save = Join-Path $backup $rel
        New-Item -ItemType Directory -Path (Split-Path -Parent $save) -Force | Out-Null
        Copy-Item -LiteralPath $to -Destination $save -Force
    }
}
Write-Host "Backup: $backup"
foreach ($rel in $baseline.Keys) {
    $to = Join-Path $root $rel
    New-Item -ItemType Directory -Path (Split-Path -Parent $to) -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $src $rel) -Destination $to -Force
}
& (Join-Path $root 'scripts/validate.ps1') -Format
if ($LASTEXITCODE -ne 0) { throw 'Validation failed. Do not publish.' }
& git diff --check
if ($LASTEXITCODE -ne 0) { throw 'Review Git diff before publishing.' }
& git status --short
Write-Host 'Refinement imported and validated. No commit, push or tag made.' -ForegroundColor Green
