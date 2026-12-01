# Build

## Requirements (Windows 10/11 x64)

- Rust stable ≥ 1.88 with the MSVC toolchain
  (Visual Studio Build Tools, workload "Desktop development with C++").
- **CMake** in `PATH` (builds the bundled libopus 1.6). Either the VS
  component "C++ CMake tools for Windows" or `winget install Kitware.CMake`.

The UI renders with Skia on Direct3D (downloads a prebuilt Skia during the
first build). If that download ever fails, build with
`--no-default-features` to use the OpenGL renderer instead.

## Run

```powershell
cargo run -p orbit-desktop                      # debug, logs also in the console
$env:ORBIT_LOG="debug"; cargo run -p orbit-desktop
cargo build -p orbit-desktop --release          # target\release\orbit.exe
```

Files (all in `%APPDATA%\Orbit`, nothing else is written or cached):
`config.toml`, `orbit.log` (this run, capped at 16 MiB) and `orbit.previous.log`
(the run before). Interrupted-save leftovers and old invalid-config backups are
removed at startup. Configurações › Diagnóstico › "Abrir pasta" opens it.

First room: allow Orbit in the Windows Firewall prompt (see `NETWORK.md`).

## Package for friends

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

Produces `dist\Orbit-<version>.zip` with a self-contained
`Orbit.exe` (embedded icon, Visual C++ runtime DLLs bundled app-local). Nothing else is shipped (no read-me files).
With [Inno Setup 6](https://jrsoftware.org/isinfo.php) installed it also builds
`dist\Orbit-Setup-<version>.exe` from `scripts\installer.iss`: per-user install
in `%LOCALAPPDATA%\Programs\Orbit` (no administrator rights), Start menu and
optional desktop shortcut, closes a running Orbit before updating, and the
uninstaller offers to remove `%APPDATA%\Orbit`. The firewall rule (added from
inside Orbit) is not removed by the uninstaller: it needs administrator rights.
Everyone in a room must use the same protocol version (v8: Orbit 0.16 and later).

Settings from older builds in `%APPDATA%\ProjectOrbit` are moved to
`%APPDATA%\Orbit` on first launch.

## Checks

```powershell
cargo clippy --workspace --all-targets
```

## Two-PC test checklist

1. Both PCs on the same Radmin VPN / Tailscale network.
2. Host: Criar sala → choose monitor/window, the VPN adapter, quality, apps → Criar sala.
3. Copy the invite, send it privately. Viewer: Entrar em sala → paste → Entrar.
4. Host: Iniciar transmissão. Press **D** on both sides for real measurements.
5. Things to report back (from the diagnostics overlay and `orbit.log`):
   encoder chosen, capture/encode fps, encode latency, received Mbps, decode
   time, presented fps, late frames, audio underruns, CPU/GPU usage in Task
   Manager, and any `WARN` lines.

## UI preview tool (no Windows needed)

```powershell
cd tools\ui-preview
cargo run --release -- ..\..\preview 1.25
```

Uses sample data only to review layouts; the application never shows invented data.

## Releases

Releases are built by GitHub Actions (`.github/workflows/release.yml`). Bump
`version` in the root `Cargo.toml`, merge, then push a matching tag:

```powershell
git tag v0.16.0
git push origin v0.16.0
```

The workflow builds the installer and the zip on Windows, signs the update
manifest (`orbit-update.txt`) and attaches them,
with the installer's SHA-256 and a copy named `Orbit-Setup.exe` (the stable
download link in the README), to a draft release. Review the notes and publish it.
If `docs/release-notes/v<version>.md` exists it becomes the release text.

### Update signing key (once)

Installed copies only accept updates signed with the project's key. Create it
once, on your own PC:

```powershell
cargo run -p orbit-sign -- keygen
```

It writes the public key to `app/orbit-desktop/assets/update-key.txt` (commit
it) and prints the secret key. Add the secret on GitHub as the repository
secret `ORBIT_UPDATE_KEY` (Settings › Secrets and variables › Actions) and keep
a copy in a password manager. Without it the release workflow fails, and if it
is lost, installed copies stop accepting updates until people reinstall by
hand. Builds with an empty key file simply never check for updates (forks).

## Translations

Interface text is written in Portuguese and wrapped with `@tr("...")` in
`.slint` files and `tr!("...")` in Rust. English lives in
`app/orbit-desktop/translations/en/LC_MESSAGES/orbit-desktop.po`; a string
missing there simply shows in Portuguese. The language follows Windows unless
changed in Configurações › Aparência.
