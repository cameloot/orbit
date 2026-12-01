# Privacy policy

Orbit collects no data. There is no account, no telemetry, no analytics and no Orbit server.

## Connections Orbit makes

- **Rooms.** When you create or join a room, Orbit connects directly to the other people in it, at the addresses in the invite you share or receive. Screen, sound, names and room messages travel encrypted end to end (QUIC with TLS 1.3) and are never stored.
- **Internet rooms (optional).** When you create a room with "Internet (no VPN)" access, Orbit asks your own router (UPnP or NAT-PMP) to open a port while the room is open, and your public address goes into the invite.
- **Updates.** When Orbit opens, and when you click "Check for updates", it downloads a small file from this project's GitHub releases to see if there is a new version. GitHub receives the request like any download (see [GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)). The automatic check can be turned off in Settings › App.
- **Links you click** (Microsoft Store pages for codecs, this repository) open in your browser.

## Data kept on your PC

Settings, the log (`orbit.log`, which never contains invites, keys or display names), the `diagnostics` folder if you turn on developer mode (numbers about Orbit's own memory, CPU and room quality, plus a description of the PC's GPUs, security software and firewall; no addresses or names) and, if you use a fixed invite, that room's keys encrypted for your Windows user. All of it is in `%APPDATA%\Orbit`, and the uninstaller offers to delete it. "Copy report" only copies text to your clipboard; nothing is sent.
