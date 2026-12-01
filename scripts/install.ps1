# Installs or updates Orbit from the command line: fetches the latest release from GitHub, checks the installer against the SHA-256 published with it, and runs it silently for the current user (no administrator needed), inside a script block so the caller's session settings stay as they were. Usage: irm https://raw.githubusercontent.com/Cameloot/orbit/main/scripts/install.ps1 | iex
& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    # Windows PowerShell 5.1 may still default to older TLS versions.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'Orbit needs 64-bit Windows 10 or 11.'
    }

    $repo = 'Cameloot/orbit'
    Write-Host 'Orbit: looking for the latest version...'
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers @{ 'User-Agent' = 'orbit-install' }
    $version = $release.tag_name.TrimStart('v')
    $setupName = "Orbit-Setup-$version.exe"
    $setupAsset = $release.assets | Where-Object { $_.name -eq $setupName } | Select-Object -First 1
    $hashAsset = $release.assets | Where-Object { $_.name -eq "$setupName.sha256.txt" } | Select-Object -First 1
    if (-not $setupAsset -or -not $hashAsset) {
        throw "Release $($release.tag_name) has no $setupName or its checksum."
    }

    $dir = Join-Path ([IO.Path]::GetTempPath()) ("orbit-install-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $dir | Out-Null
    try {
        $setup = Join-Path $dir $setupName
        Write-Host "Orbit: downloading $version..."
        Invoke-WebRequest -Uri $setupAsset.browser_download_url -OutFile $setup -UseBasicParsing
        # Saved to disk and read as text: GitHub serves release files as
        # binary, and Windows PowerShell then hands back bytes, not text.
        $hashFile = Join-Path $dir 'setup.sha256.txt'
        Invoke-WebRequest -Uri $hashAsset.browser_download_url -OutFile $hashFile -UseBasicParsing
        $found = [regex]::Match([IO.File]::ReadAllText($hashFile), '\b[0-9A-Fa-f]{64}\b')
        if (-not $found.Success) {
            throw 'The published checksum could not be read. Nothing was installed.'
        }
        $expected = $found.Value.ToUpperInvariant()
        $actual = (Get-FileHash -Algorithm SHA256 -Path $setup).Hash.ToUpperInvariant()
        if ($actual -ne $expected) {
            throw 'The download does not match the published SHA-256. Nothing was installed.'
        }

        Write-Host 'Orbit: installing...'
        $p = Start-Process -FilePath $setup -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/SP-' -Wait -PassThru
        if ($p.ExitCode -ne 0) {
            throw "The installer stopped with code $($p.ExitCode)."
        }
        $exe = Join-Path $env:LOCALAPPDATA 'Programs\Orbit\Orbit.exe'
        Write-Host "Orbit $version installed. Open it from the Start menu, or run: & '$exe'"
    }
    finally {
        Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
    }
}
