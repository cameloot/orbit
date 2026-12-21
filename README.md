# Orbit

[Português](README.pt-BR.md)

Orbit lets you watch a friend's screen as if you were sitting next to them. One person opens a room, sends an invite, and everyone who joins can share a screen, a window or a game, with the sound of the app they picked. The video goes straight from one PC to the others over your private network. There are no accounts and no servers in the middle.

It is a screen sharing app and nothing else. It has no voice chat and never touches the microphone, it sends no usage data anywhere, and nobody watching can control your computer.

## Download

**[Orbit for Windows (installer)](https://github.com/Cameloot/orbit/releases/latest/download/Orbit-Setup.exe)**

Every release is on the [releases page](https://github.com/Cameloot/orbit/releases), with a portable zip and the SHA-256 of the installer if you want to check the file before running it. The installer works per user and does not ask for administrator rights.

You need Windows 10 (1903 or newer) or Windows 11, 64 bit. On Windows 11 and updated Windows 10 (2004 or newer) Orbit automatically includes eligible applications with audio sessions, or you can select them manually. Recognized communication apps and Orbit itself are excluded. On older Windows 10 it sends an output device’s sound, pausing when a recognized chat app is detected on that device. Browser calls and unrecognized chat apps cannot always be isolated. For best results everyone in the room should be on the same Orbit version, and on the same private network (Radmin VPN, Tailscale, ZeroTier…) unless the host opened the room to the internet.

### From the command line

PowerShell, no administrator needed. It downloads the latest installer from the releases page, checks it against the published SHA-256 and installs it silently ([read the script](scripts/install.ps1)):

```powershell
irm https://raw.githubusercontent.com/Cameloot/orbit/main/scripts/install.ps1 | iex
```

With winget, once the package is accepted into the winget catalog:

```
winget install Cameloot.Orbit
```

### "Windows protected your PC" or an antivirus warning

When you open the installer, Windows may show a blue **"Windows protected your PC"** screen (SmartScreen), and some antivirus programs may flag it. This is expected for a new app from a small project, and it does not mean the file is a virus:

- Windows trusts programs by **reputation**: files signed with a paid code signing certificate, downloaded by many people for a long time. Orbit is new and not code signed yet, so Windows simply doesn't know it.
- Some antivirus engines are also wary of what any screen sharing app does by nature: capturing the screen and the sound of other apps and opening a network connection.

To run it anyway: click **More info**, then **Run anyway**. If you would rather check first, compare the installer's SHA-256 with the one on the releases page (`Get-FileHash Orbit-Setup.exe` in PowerShell), read the code, or build it yourself (below).

### How the installer is made

Nobody builds the installer on their own PC. Everything happens in public, from the code in this repository:

1. A version tag (like `v0.19.0`) starts the [Release workflow](.github/workflows/release.yml) on GitHub Actions, on a clean Windows machine provided by GitHub.
2. It checks that the tag matches the version in `Cargo.toml` and compiles Orbit from source with `cargo build --release` ([scripts/package.ps1](scripts/package.ps1)).
3. [Inno Setup](https://jrsoftware.org/isinfo.php) packs `Orbit.exe` and the Visual C++ runtime into the installer, following [scripts/installer.iss](scripts/installer.iss). It installs only for your user (no administrator rights), with an uninstaller in Windows Settings.
4. The workflow computes the SHA-256 of the installer and signs the update file (`orbit-update.txt`) with the project's Ed25519 key, which only exists as a secret of the repository. Orbit installs an update only when that signature checks out.
5. Everything goes to a draft release, which the maintainer reviews before publishing.

Anyone can open the Actions log of a release and see each step, or run `scripts/package.ps1` and get the same program.

### Code signing policy

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org) (application in progress; until it is approved, releases are unsigned). Who can sign, what gets signed and the privacy policy: [CODE_SIGNING.md](CODE_SIGNING.md). Orbit collects no data: [PRIVACY.md](PRIVACY.md).

## Screenshots

<p align="center">
  <img src="docs/screenshots/home.png" alt="Home screen" width="800">
</p>

| Room | Joining |
|---|---|
| <img src="docs/screenshots/room.png" alt="Room with the invite, people and controls"> | <img src="docs/screenshots/join.png" alt="Join room screen"> |

<p align="center">
  <img src="docs/screenshots/about.png" alt="Settings, About page" width="800">
</p>

## How it works

1. The host clicks **Criar sala** (Create room), picks what to share (a whole screen, part of it, or a window) and which network to use. Usually that's a private network like Radmin VPN or Tailscale; friends without one can join over the internet if the host turns that on for the room. The invite is copied to the clipboard.
2. Friends paste the invite in **Entrar em sala** (Join room).
3. In the room, anyone can share. Shared screens show up as cards; watch one, several side by side, or all of them. Each screen has its own volume.

The first time you open Orbit it asks to add a Windows Firewall rule, so friends can reach the rooms you host. Windows asks for confirmation once.

## What it does

- Captures a monitor, part of a monitor, a window or a game with Windows Graphics Capture, and encodes it on the GPU (NVENC, AMF or Quick Sync) in AV1, HEVC or H.264, the best one everyone in the room can play.
- Automatically shares eligible app audio by default; manual selection remains available. Recognized Discord, TeamSpeak, WhatsApp and other communication processes are excluded in per-app mode. Mixed audio in browsers or unknown apps may include calls, so use manual selection for sensitive conversations.
- Adjusts to each person's connection. A slow link first gets fewer bits at the same resolution, then a lighter version of the stream, and the others are not affected.
- Three priorities when sharing: Balanced, Best quality (keeps sharpness for text and pixel art) and Smooth (lowest delay).
- Encrypts everything with TLS 1.3 over QUIC. The invite is short (about 48 characters) and carries part of the host's key fingerprint, so nobody can pretend to be the room. The host can remove anyone and replace the invite.
- Updates itself: when Orbit opens it checks GitHub once for a newer version, and installs it only after checking its signature. This can be turned off in the settings, and it never checks again while running.
- Optional internet access per room, for friends without a VPN. Orbit asks the router for a random port only while the room is open, checks every address before doing any work, and the host approves each person who comes in that way. Off by default; the option can be hidden entirely.
- Zoom into any screen you watch (Ctrl + mouse wheel, drag to move), just for you. Right-click to point at something: everyone watching, and the person sharing, sees a mark with your name.
- Balances loudness between screens and remembers each friend's volume.
- Fixed invite (optional, private network only): the same invite every time, so it can stay pinned in your group chat.
- Floating window, fullscreen, keyboard shortcuts, themes, tray icon, and a Portuguese or English interface that follows Windows (changeable in the settings).
- "Copy report" in the settings gathers versions, graphics card and the end of the log for whoever is helping you. Nothing is sent anywhere.

What it does not do: it does not get around DRM. Netflix, Disney+ and similar apps show up black in any capture, and Orbit says so.

## Building from source

You need Windows 10 or 11, a recent stable [Rust](https://rustup.rs) toolchain and the MSVC build tools.

```powershell
cargo build -p orbit-desktop --release
```

The program ends up in `target\release\orbit.exe`. To produce the zip and, with [Inno Setup](https://jrsoftware.org/isinfo.php) installed, the installer:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\package.ps1
```

More detail is in [docs/BUILD.md](docs/BUILD.md). The design is described in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and the network and security choices in [docs/NETWORK.md](docs/NETWORK.md) and [docs/SECURITY.md](docs/SECURITY.md).

## Contributing

Bug reports, ideas and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first: it explains what fits the project, how to propose a change and what a pull request needs (screenshots or a short recording for anything you can see or feel). Every change is reviewed before it is merged.

Security problems should be reported privately, as described in [SECURITY.md](SECURITY.md).

## License

Orbit is free software under the [GNU General Public License v3.0](LICENSE). You can use it, study it, change it and share it; if you distribute a modified version, its source has to be available under the same license.

The interface is built with [Slint](https://slint.dev), used under the Slint Royalty-free License.

<a href="https://slint.dev"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg#gh-light-mode-only" height="60"><img alt="Made with Slint" src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-dark.svg#gh-dark-mode-only" height="60"></a>
