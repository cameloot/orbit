# Security

## Principles

- One-way media only: no remote input, no remote commands, no file transfer.
- No voice: no microphone API is used anywhere; communication apps are never captured.
- Nothing listens unless a room is open; the listener binds one chosen adapter address
  (plus the internet-facing ones, only for rooms that opt in to internet access).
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
| Invite | `orbit://` + base64url(version and flags, IPv4 or IPv6 address, port only when not 47800, 12-byte pin, 12-byte secret, checksum): 48 characters for an IPv4 room on the default port. Internet rooms use v3, which lists up to 4 addresses (private network first). Strict parser, length capped before decoding. The expiry is not in the invite; the host enforces it. |
| Expiry | Enforced by the host for new joins (15 min to 24 h, configurable). |
| Fixed room | Optional ("Convite fixo"), private network only: the room's certificate, key and secret are kept between sessions so the invite stays the same and never expires. Stored only encrypted with DPAPI for the Windows user (`fixed-room.bin`); a copied file is useless on another account or PC. "Novo convite" rotates the secret and saves it; "Esquecer" deletes the file and the old invite stops working. Never offered for internet rooms. |
| Pointer marks | A mark is a stream id and two 16-bit coordinates, relayed by the host only to people watching that screen and to its presenter, at most one per 0.3 s per participant. The presenter's overlay is a click-through, never-focused window excluded from capture (`WDA_EXCLUDEFROMCAPTURE`); if exclusion is unavailable it is not shown. It is only drawn: nothing reaches the presenter's input. |
| Revocation | "Novo convite" rotates the secret: the old invite stops admitting anyone; connected viewers stay. Closing the room revokes everything. |
| Removal | Host can remove any participant: token banned for the room's life, address banned for 24 h, removed viewers cannot resume. |
| Resume | After a network drop a viewer may resume its identity for 2 min with its session token **and** a valid HMAC for the secret it joined with. |
| Admission limits | Per-address token bucket (burst 6, 1 per 2 s), 5 auth failures → 2 min block, bounded table (1024 entries), room capacity (1 to 8), 8 s handshake and 5 s hello timeouts. IPv6 is limited per /64 (a home network gets a whole /64, so per-address limits would be trivial to dodge). |
| Message limits | Control messages ≤ 16 KiB (length checked before allocation), video frames ≤ 8 MiB, audio datagrams ≤ 1275 B payload; unknown flags/types rejected; postcard decoding is bounds-checked. |
| Participant sharing | Only authenticated participants can present, only when the host allows it (toggle, default on), rate limited, ≤ 6 screens per room; announced sizes are validated. Uploaded frames are accepted only from a participant that is presenting and are relayed under **its own** id (audio datagrams are restamped), so nobody can inject or impersonate another screen. The host can stop any participant's sharing at once. |
| Updates | Checked once when Orbit opens (never in the background), and only if enabled in Configurações › Aplicativo. The app downloads `orbit-update.txt` from the latest GitHub release: version, installer name, SHA-256 and an Ed25519 signature over the three. The public key is built into the app; the private key exists only as the `ORBIT_UPDATE_KEY` secret of the release workflow. The installer runs only if its hash matches a manifest signed by that key and the version is newer, so a compromised download page or account cannot ship a fake installer, and an old release cannot be replayed as new. Downloads go over HTTPS (WinHTTP, system proxy) with size caps. |
| Resource bounds | Bounded queues everywhere (per-viewer video queue, time-bounded in-flight queue (≤ ~0.8 s), reorder buffer ≤ 90 frames, audio jitter buffer ≤ 1 s, mixer FIFOs ≤ 2 s). |

## Joining over the internet (opt-in)

Off unless the host picks "Internet (sem VPN)" access when creating a room, and the
option itself can be hidden in Configurações › Rede. Viewers choose nothing:
they try the invite's addresses, private network first. Every layer above
still applies (pinned TLS 1.3, HMAC proof, limits); on top of that:

| Layer | Implementation |
|---|---|
| Separate sockets | The internet listeners are extra endpoints bound only to the addresses that face the internet (the route to a public address, never a VPN adapter, never every interface), on a **random port** in 49152 to 65535 per room. The private-network endpoint is untouched, so VPN joins cost nothing extra. Same transport settings: stream quality is identical. |
| Router mapping | UPnP IGD, or NAT-PMP when the router has no UPnP (PCP routers answer it too), always with a 1 h lease renewed every 20 min, deleted when the room closes and when Orbit exits. NAT-PMP answers are accepted only from the adapter's own default gateway. Routers that only take permanent mappings get one that is deleted on close and, after a crash, on the next start. The router is asked only on the internet-facing adapter, and its control URLs must come from the address that answered discovery. |
| No pointless exposure | If the router's own address is private (CGNAT, double NAT) nothing is mapped and the room says so. Listeners nobody outside can reach are closed right away. |
| IPv6 | Only a global address (Teredo, 6to4 and documentation ranges excluded), usually the temporary privacy address. A firewall pinhole is asked from the router when it offers IGDv2, with the same lease rules. |
| Address validation | Every connection attempt from the internet must first echo a stateless QUIC Retry token (one extra round trip, at join only). Spoofed floods cost no state and cannot get someone else's address blocked. Limits and failure counts apply only to validated addresses. |
| Handshake budget | At most 8 internet handshakes in progress and 64 queued attempts; anything beyond is dropped silently (`ignore`, no reply). |
| Host approval | Every new member arriving from the internet waits (`Waiting`) until the host clicks Accept; credentials are checked first, so a bad invite never reaches the host. At most 3 requests at once, 90 s to answer; declining counts as a failed attempt for that address. Someone already admitted coming back after a drop (resume token) is not asked again. With "Aprovar quem entrar" the same applies on the private network too. |
| Circuit breaker | After 30 failed attempts from the internet the room stops accepting from there for the rest of its life (silently); people already in stay, and the host is told. |
| Short invites | Internet rooms cap the invite at 1 hour whatever the setting, and permanent rooms will never be offered over the internet. |
| No handover | An internet room cannot be passed to someone else (they reach it through this PC's router); leaving ends it. |

Not done on purpose: relays and hole punching through third-party servers
(they would add a party that sees traffic metadata) and plaintext anything.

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
  share invites privately. Removal + "Novo convite" is the response. Over the
  internet they also need the host's approval.
- An internet room's invite reveals the host's public address to whoever holds it.
- UPnP opens a port on the router while the room is open; a buggy router may
  ignore the lease. Orbit always deletes the mapping itself.
- Address bans assume one participant per VPN address.
- Decoders (Media Foundation H.264, libopus) parse peer-supplied data; they are
  OS / upstream components kept current by Windows Update and the `opus` crate.
