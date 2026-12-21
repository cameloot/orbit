# Privacy policy

Orbit collects no data. There is no account, no telemetry, no analytics and no Orbit server.

## Connections Orbit makes

- **Rooms.** When you create or join a room, Orbit connects directly to the other people in it, at the addresses in the invite you share or receive. Screen, sound, names and room messages travel encrypted end to end (QUIC with TLS 1.3) and are never stored.
- **Internet rooms (optional).** When you create a room with "Internet (no VPN)" access, Orbit asks your own router (UPnP or NAT-PMP) to open a port while the room is open, and your public address goes into the invite.
- **Updates.** When Orbit opens, and when you click "Check for updates", it downloads a small file from this project's GitHub releases to see if there is a new version. GitHub receives the request like any download (see [GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)). The automatic check can be turned off in Settings › App.
- **Links you click** (Microsoft Store pages for codecs, this repository) open in your browser.

## Shared content audio

By default, on Windows with process loopback, Orbit discovers eligible local render sessions and includes their application process trees. Recognized communication apps and Orbit itself are excluded; manual selection and an audio-off switch remain available. Detection uses process names and is periodic: unknown communication apps, browser calls, and newly created helper processes cannot be guaranteed to be isolated. Legacy output-device sharing may contain any sound on the chosen device between checks. Disable content audio or choose only known safe apps before sharing sensitive conversations. No microphone recording is added.

## Data kept on your PC

Settings, the log (`orbit.log`, which never contains invites, keys or display names), the `diagnostics` folder if you turn on developer mode (numbers about Orbit's own memory, CPU and room quality, plus a description of the PC's GPUs, security software and firewall; no addresses or names) and, if you use a fixed invite, that room's keys encrypted for your Windows user. All of it is in `%APPDATA%\Orbit`, and the uninstaller offers to delete it. "Copy report" only copies text to your clipboard; nothing is sent.

### Explicit room favorites (0.25.0)

If you choose to save a favorite, Orbit stores its label and invite locally in
`favorite-rooms.bin`, encrypted with Windows DPAPI for the current user. Favorites
are never populated automatically and can be removed individually. Temporary
invites may expire. The existing last-source preferences are not a room history.
Audio exclusions and volume rules are local application preferences.

### Orbit Connect (0.26.0)

Orbit Connect is off by default and works only while the application window
is open (including minimized); closing the window to the tray stops Connect.
A selected supported local IPv4 network is required. It does not discover
users on the Internet, maintain a central contact database, scan networks,
publish presence broadcasts, or create router port mappings. Ordinary room
invitations and their existing networking behavior are unchanged.

The local certificate/private key and contact aliases/codes are stored in
`connect-identity.bin` and `connect-contacts.bin`, protected by DPAPI for
the current Windows user. The displayed short ID is for reference only;
the full exchanged contact code contains a SHA-256 certificate fingerprint
and the selected private IPv4 address. Exchange that code with known
contacts through a trusted channel; it is not a password. Updating a
contact's address with the same fingerprint preserves its identity.

The selected listener uses UDP 47896. The receiver accepts only on-link
addresses explicitly saved for approved contacts. Mutual TLS 1.3 proves
possession of the corresponding certificates' keys, without 0-RTT or
resumption. On-demand availability checks and invites travel over that
encrypted private connection. An accepted direct invitation contains the
normal room credential with public fallback addresses removed. The
recipient must explicitly accept within 60 seconds. The existing room
credential remains subject to the normal room admission and expiry
policies; the direct invitation does not turn a reusable room link into
a per-recipient one-time room secret. Contact removal closes the existing
Connect listener and removes the corresponding authorization.
