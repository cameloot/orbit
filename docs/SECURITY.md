# Security

## Principles

- One-way media only: no remote input, no remote commands, no file transfer.
- No voice: no microphone API is used anywhere; communication apps are never captured.
- Nothing listens unless a room is open; the listener binds one chosen adapter address.
- No telemetry, no automatic outbound connections, no central servers.
- Display names are labels, never identity or authorization.
- Established cryptography only (rustls + ring via Quinn). No custom algorithms.
- Secrets (room secret, invite text, session tokens) never reach logs or `Debug`.

## Local hardening (no runtime cost)

- DLL search limited to the app folder and System32 (`SetDefaultDllDirectories`,
  current directory removed): no DLL planting from Downloads or the CWD.
- Copied invites carry the clipboard markers that keep them out of Win+V
  history, cloud clipboard sync and clipboard monitors.
- While a whole monitor is shared, Orbit's window is excluded from capture
  (`WDA_EXCLUDEFROMCAPTURE`): the invite and room panel never go out, no mirror tunnel.
- Firewall: one program rule ("Orbit") for the installed executable, asked on
  first launch and created only with the user's UAC consent.

## Room trust model

| Element | Implementation |
|---|---|
| Transport | QUIC (Quinn) with TLS 1.3 only, 0-RTT and session resumption disabled. No plaintext path exists. |
| Host identity | Fresh ECDSA P-256 self-signed certificate per room. The first 96 bits of its SHA-256 fingerprint are in the invite and **pinned** by viewers (`PinnedVerifier`); TLS 1.3 signatures are still verified. Faking a certificate with the same 96 bits is a second-preimage search of about 2^96 hashes, out of reach within an invite's lifetime. |
| Room secret | 96 bits from the OS CSPRNG (`ring::rand::SystemRandom`), wiped on drop. It can only be guessed online, against the host's admission limits below, so 96 bits leaves a margin of many orders of magnitude while keeping the invite short. |
| Room id | Derived from the pinned bits (`SHA-256("orbit-room-id-v2" ‖ pin)`), so it is not in the invite; used as the TLS exporter context and checked in `Hello`. |
| Proof of possession | Viewer sends `HMAC-SHA256(secret, TLS exporter("EXPORTER-orbit-room-auth-v1", room_id))`. Bound to the TLS session: cannot be replayed or relayed. The secret itself never crosses the wire. Verified in constant time. |
| Invite | `orbit://` + base64url(version and flags, IPv4 or IPv6 address, port only when not 47800, 12-byte pin, 12-byte secret, checksum): 48 characters for an IPv4 room on the default port. Strict parser, length capped before decoding. The expiry is not in the invite; the host enforces it. |
| Expiry | Enforced by the host for new joins (15 min to 24 h, configurable). |
| Revocation | "Novo convite" rotates the secret: the old invite stops admitting anyone; connected viewers stay. Closing the room revokes everything. |
| Removal | Host can remove any participant: token banned for the room's life, address banned for 24 h, removed viewers cannot resume. |
| Resume | After a network drop a viewer may resume its identity for 2 min with its session token **and** a valid HMAC for the secret it joined with. |
| Admission limits | Per-IP token bucket (burst 6, 1 per 2 s), 5 auth failures → 2 min block, bounded table (1024 IPs), room capacity (1 to 8), 8 s handshake and 5 s hello timeouts. |
| Message limits | Control messages ≤ 16 KiB (length checked before allocation), video frames ≤ 8 MiB, audio datagrams ≤ 1275 B payload; unknown flags/types rejected; postcard decoding is bounds-checked. |
| Participant sharing | Only authenticated participants can present, only when the host allows it (toggle, default on), rate limited, ≤ 6 screens per room; announced sizes are validated. Uploaded frames are accepted only from a participant that is presenting and are relayed under **its own** id (audio datagrams are restamped), so nobody can inject or impersonate another screen. The host can stop any participant's sharing at once. |
| Updates | Checked once when Orbit opens (never in the background), and only if enabled in Configurações › Aplicativo. The app downloads `orbit-update.txt` from the latest GitHub release: version, installer name, SHA-256 and an Ed25519 signature over the three. The public key is built into the app; the private key exists only as the `ORBIT_UPDATE_KEY` secret of the release workflow. The installer runs only if its hash matches a manifest signed by that key and the version is newer, so a compromised download page or account cannot ship a fake installer, and an old release cannot be replayed as new. Downloads go over HTTPS (WinHTTP, system proxy) with size caps. |
| Resource bounds | Bounded queues everywhere (per-viewer video queue, time-bounded in-flight queue (≤ ~0.8 s), reorder buffer ≤ 90 frames, audio jitter buffer ≤ 1 s, mixer FIFOs ≤ 2 s). |

## Verified behaviour (loopback run)

Executed with the real session/network/security crates on 127.0.0.1:
join + 240 frames delivered byte-exact and in order; old invite rejected after
rotation (`BadCredentials`); room full rejected (`RoomFull`); removed viewer
ends with `Removed`; graceful leave reported to the host.

## Unsafe code

`unsafe_code = "deny"` workspace-wide. It is allowed only in the Windows FFI
modules (`orbit-gpu`, `orbit-capture`, `orbit-video`, `orbit-decoder`,
`orbit-audio`, the adapter list in `orbit-network`) and for the volatile wipe of
the room secret. Each block carries a `SAFETY:` justification.

## Residual risks

- Anyone who obtains a valid invite can join until it expires or is rotated:
  share invites privately. Removal + "Novo convite" is the response.
- Address bans assume one participant per VPN address.
- Decoders (Media Foundation H.264, libopus) parse peer-supplied data; they are
  OS / upstream components kept current by Windows Update and the `opus` crate.
