# From the top level of a clean Orbit Git checkout:
# & "<extracted>\orbit\scripts\update-github.ps1" -SourceRoot "<extracted>\orbit"
# Copies the source without touching Git history or local keys, then validates.
# Does not commit, push, tag or publish: review the diff first.
param(
    [Parameter(Mandatory=$true)]
    [string]$SourceRoot
)

$ErrorActionPreference = 'Stop'
$src = (Resolve-Path -LiteralPath $SourceRoot).Path
$root = (& git rev-parse --show-toplevel)
if ($LASTEXITCODE -ne 0 -or -not $root) { throw 'Open PowerShell in the Orbit Git checkout.' }
$root = (Resolve-Path -LiteralPath $root).Path
if ((Get-Location).ProviderPath -ne $root) { throw 'Run this script at the root of the Orbit repository.' }
if ($src -eq $root) { throw 'Source and destination must be different directories.' }
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { throw 'Install Rust and Windows MSVC build tools first.' }

function Get-OrbitVersion([string]$path) {
    $match = Select-String -LiteralPath (Join-Path $path 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $match) { throw "Cargo.toml version not found: $path" }
    return $match.Matches[0].Groups[1].Value
}

if ((Get-OrbitVersion $src) -ne '0.28.1') { throw 'Wrong source archive: expected version 0.28.1.' }
if ((Get-OrbitVersion $root) -notin @('0.25.0', '0.26.0', '0.26.1', '0.27.0', '0.27.1', '0.27.2', '0.27.3', '0.27.4', '0.28.0')) { throw 'Expected a 0.25.0 through 0.28.0 checkout; review and merge manually if the version differs.' }
$status = @(& git status --porcelain)
if ($LASTEXITCODE -ne 0 -or $status.Count -gt 0) { throw 'Commit or stash all pending changes before importing.' }
Write-Host 'Importing Orbit 0.28.1 (no history or local key changes)...'
& robocopy $src $root /E /XD .git target dist .codex /XF update-key.txt NOVO_*.md ATUALIZACAO.md QOL_E_ESTABILIDADE.md /NFL /NDL /R:2 /W:1
$copyResult = $LASTEXITCODE
if ($copyResult -gt 7) { throw "Robocopy failed: $copyResult" }
if ((Get-OrbitVersion $root) -ne '0.28.1') { throw 'Import did not update Cargo.toml.' }
# Explicitly remove the retired files from the checkout. Never mirror-delete
# arbitrary files or touch the encrypted local user-data directory.
foreach ($retired in @('app/orbit-desktop/src/favorites.rs', 'scripts/apply-refinement.ps1', 'ATUALIZACAO.md', 'QOL_E_ESTABILIDADE.md', 'NOVO_0.25.0.md', 'NOVO_0.26.0.md', 'NOVO_0.26.1.md', 'NOVO_0.27.0.md', 'NOVO_0.27.1.md', 'NOVO_0.27.2.md', 'NOVO_0.27.3.md', 'NOVO_0.27.4.md')) {
    $path = Join-Path $root $retired
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        Remove-Item -LiteralPath $path -Force
    }
}

# Some old checkouts accidentally retained a full Orbit 0.22.1 workspace
# inside docs/. Its actual documentation already exists at docs/<name>.
# Remove only these known tracked duplicate paths, and only when the nested
# manifest identifies that old version. Never mirror-delete arbitrary files.
$nested = Join-Path $root 'docs\Cargo.toml'
if ((Test-Path -LiteralPath $nested -PathType Leaf) -and ((Get-OrbitVersion (Join-Path $root 'docs')) -eq '0.22.1')) {
    $duplicate = @('docs/app', 'docs/crates', 'docs/docs', 'docs/.github',
        'docs/tools', 'docs/scripts', 'docs/brand', 'docs/Cargo.toml',
        'docs/Cargo.lock', 'docs/rustfmt.toml', 'docs/rust-toolchain.toml',
        'docs/.gitattributes', 'docs/.gitignore', 'docs/CODE_OF_CONDUCT.md',
        'docs/CODE_SIGNING.md', 'docs/CONTRIBUTING.md', 'docs/LICENSE',
        'docs/PRIVACY.md', 'docs/README.md', 'docs/README.pt-BR.md')
    & git rm -r --ignore-unmatch -- @duplicate
    if ($LASTEXITCODE -ne 0) { throw 'Could not remove obsolete nested workspace. Review the checkout.' }
}

& (Join-Path $root 'scripts\validate.ps1') -Format
if ($LASTEXITCODE -ne 0) { throw 'Validation failed. Do not publish.' }
& git diff --check
if ($LASTEXITCODE -ne 0) { throw 'Git diff check failed. Review before publishing.' }
& git diff --cached --check
if ($LASTEXITCODE -ne 0) { throw 'Staged diff check failed. Review before publishing.' }
& git diff --stat
& git diff --cached --stat
& git status --short
Write-Host 'Ready for review. No commit, push or tag has been made.' -ForegroundColor Green
