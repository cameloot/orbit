# Builds Orbit in release mode and packs it into dist\: a portable zip (Orbit.exe plus the Visual C++ runtime DLLs) and, when Inno Setup 6 or 7 is installed, the installer with its SHA-256 next to it. Run from the project root: powershell -ExecutionPolicy Bypass -File scripts\package.ps1

$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches.Groups[1].Value
Write-Host "Building Orbit $version (release)..."
cargo build -p orbit-desktop --release --locked
if ($LASTEXITCODE -ne 0) { throw "build failed" }

$out = "dist\Orbit-$version"
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item target\release\orbit.exe "$out\Orbit.exe"

foreach ($dll in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")) {
    $src = Join-Path $env:WINDIR "System32\$dll"
    if (Test-Path $src) { Copy-Item $src $out }
}

$zip = "dist\Orbit-$version.zip"
Remove-Item -Force $zip -ErrorAction SilentlyContinue
Compress-Archive -Path "$out\*" -DestinationPath $zip
Write-Host "Ready: $zip"

$iscc = @(
    (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source,
    "$env:LOCALAPPDATA\Programs\Inno Setup 7\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 7\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 7\ISCC.exe",
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) {
    Write-Host "Inno Setup not found: skipped the installer (the zip is ready)."
    exit 0
}
Write-Host "Inno Setup: $iscc"

$setup = "dist\Orbit-Setup-$version.exe"
$staging = "dist\.setup-staging"
Remove-Item -Recurse -Force $staging -ErrorAction SilentlyContinue
Remove-Item -Force $setup, "$setup.sha256.txt" -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $staging | Out-Null
$stagingFull = (Resolve-Path $staging).Path
& $iscc "/O$stagingFull" "/DAppVersion=$version" "/DSourceDir=..\$out" scripts\installer.iss
if ($LASTEXITCODE -ne 0) { throw "installer build failed (exit $LASTEXITCODE)" }
$built = Join-Path $staging "Orbit-Setup-$version.exe"
if (-not (Test-Path $built)) { throw "installer not produced" }
Move-Item $built $setup
Remove-Item -Recurse -Force $staging

$hash = (Get-FileHash -Algorithm SHA256 $setup).Hash
$size = (Get-Item $setup).Length
"$hash  Orbit-Setup-$version.exe  ($size bytes)" | Set-Content -Encoding ASCII "$setup.sha256.txt"
Write-Host "Ready: $setup  ($size bytes)"
Write-Host "SHA256: $hash"
