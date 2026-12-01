# Network

## Topology

Star topology: every participant connects directly to the host over any
private virtual LAN (Radmin VPN, Tailscale, ZeroTier, Hamachi, or a real LAN),
or over the internet for rooms that opt in (see below).
The host relays shared screens between participants. No matchmaking, no
external service. The host picks the adapter; Orbit suggests known VPN adapters
(name match or Tailscale's 100.64/10 range).

## Connection

1. Viewer parses the invite and opens a QUIC connection (ALPN `orbit/1`), pinning
   the first 96 bits of the host certificate fingerprint. The room id is derived
   from those bits.
2. Viewer opens one bidirectional control stream and sends `Hello`
   (protocol version, room id, HMAC proof, display name, optional resume token).
3. Host replies `Welcome` (participant id, session token, whether participants
   may share) or `Reject(reason)`.
4. Host sends `Roster`, then `StreamStarted { stream, info }` for every screen
   being shared. Nothing is received until the participant `Subscribe`s.

## Joining over the internet

Rooms created with "Internet (sem VPN)" access add internet endpoints next to the
private one: one on the local IPv4 that routes to the internet and, if the PC
has one, one on its global IPv6, both on the same random port. A background
task asks the router (UPnP IGD, then NAT-PMP) for a mapping of that port and,
when offered, an IPv6 pinhole; the mapped public address joins the invite and the invite is
reissued with the same secret (`InviteChanged`). The invite then lists up to 4
addresses: private network, IPv6, public IPv4.

Viewers try every address, the first right away and each next one 300 ms
later; the first finished handshake wins and later ones are hung up with
code 0 (the host does not count those as failures). Reconnections start with
the address that worked.

Internet endpoints validate addresses with QUIC Retry before any other work,
and new members wait for the host's approval (`Waiting`, then `Welcome` or
`Reject(Denied)`). Security details in SECURITY.md.

## Channels (protocol v10)

| Channel | Use |
|---|---|
| Control (bidi stream, highest priority) | `u32be length + postcard`. Host → participant: Roster, StreamStarted/Stopped, Demand, KeyframeRequest, PresentDenied/Stopped/Policy, RoomCodecs, Removed, Closing. Participant → host: Subscribe, Present, UploadLimited, RequestKeyframe{stream}, Report, Leave |
| Video (uni stream per frame, both directions) | `stream u32 · epoch u32 · seq u64 · pts_us i64 · flags u8` (key, discontinuity, light) + H.264 Annex B access unit |
| Audio (datagram, both directions) | `stream u32 · epoch u32 · seq u32 · pts_us i64` + one 10 ms Opus packet. The host restamps relayed datagrams with the presenter's id |

A screen's id is its presenter's participant id (0 = host). At most
`MAX_STREAMS` (6) screens at once; subscriptions ≤ 16, any of them with audio (per-screen volume is local).
Presenting is rate limited (0.8 s) and can be disabled or stopped by the host.

Close codes: 0 normal, 1 room closed, 2 removed, 3 rejected, 4 protocol error.

## Presenter upload

A guest's upload uses the same time-bounded sender and link controller as the
host's downstream links. A congested upload first lowers the main encode's
bitrate (same resolution and frame rate). Only below the profile's floor does
the guest send `UploadLimited(true)`: the host then serves that screen's light
encode to everyone and the guest sizes it to its upload; it probes the main
encode again later.

## Transport tuning

Keep-alive 1 s, idle timeout = configured connection timeout (failure
detection), initial MTU 1200 (Tailscale MTU is 1280; discovery raises it),
8 MiB stream / 32 MiB connection windows, 256 concurrent uni streams.

## Congestion and recovery

- Host: per-viewer queue of 3 frames; the queue *toward* the viewer is
  bounded by time, measured from each frame stream's acknowledgement. When the
  oldest unacknowledged frame is older than baseline + 350 ms, newer frames
  are skipped up to the next keyframe; past baseline + 800 ms every queued
  stream is reset (QUIC stops sending and retransmitting it) and the next
  keyframe carries a *discontinuity* flag so the viewer jumps straight to it.
  No viewer can accumulate seconds of delay, whatever the bitrate.
- Weak links (see `crates/orbit-session/src/link.rs`), in two steps:
  1. **Main bitrate.** A congested link lowers the main encode's bitrate
     (cut to 85% of acknowledged throughput, 2 s cooldown; ease off 5% when
     delay starts to rise; grow back when the encoder uses ≥70% of its budget
     and delay sits at baseline). The presenter encodes at the lowest rate
     among the links receiving the main stream (`Demand.main_kbps`), so the
     picture keeps its resolution and frame rate.
  2. **Light stream.** Congested in 2 of 3 seconds while already at the
     profile's floor, the viewer moves to the light encode (720p/540p, 1080p
     with "Qualidade máxima"; 30 fps; created only while needed), whose
     bitrate follows the weakest light viewer with the same AIMD rules. At its
     ceiling the viewer probes the main stream at the floor bitrate (20 s,
     doubling to 5 min after failed probes).
  After a cut, congestion while the delay is falling is the old queue
  draining (4 s grace) and is not acted on.
- Profiles (`StreamProfile`, chosen by the presenter, carried in `StreamInfo`):

  | | queue / reset budget | congestion | main floor | light max |
  |---|---|---|---|---|
  | Equilibrado | 350 / 800 ms | +200 ms | 50% | 8 Mbps |
  | Qualidade máxima | 500 / 1100 ms | +300 ms | 30% | 12 Mbps |
  | Fluidez | 250 / 600 ms | +150 ms | 50% | 8 Mbps |

  Below the congestion level, a delay creeping up (+90 ms Equilibrado, +110 ms
  Qualidade máxima, +70 ms Fluidez over the baseline) already eases the rate by
  5%, so audio datagrams sharing the queue do not arrive late.
- A presenter's own upload (participant → host) uses the same controller with
  a lower main floor: 15% of the configured rate or 2.5 Mbps. Everybody watches
  that one upload, so a full-size picture at fewer bits beats sending only the
  light encode. Measured case: an 8 Mbps uplink used to drop a 20 Mbps share to
  540p for the whole room; with this floor it stays at 1080p around 7 Mbps.
- Host numbers frames contiguously per viewer at send time (skipped frames get no number, sending resumes on a keyframe) and gives older streams higher priority, so a gap on the viewer always means "in transit".
- Viewer: reorder buffer, 2 s safety gap timeout, resync on keyframe; decoder
  queue full → resync instead of queueing.
- Audio: datagrams are never queued; Opus in-band FEC and PLC conceal losses.

Protocol v3 added the discontinuity flag; v4 the stream id, light flag and multi-presenter messages; v5 the HEVC capability (`Hello.hevc`, `RoomCodecs`) and removed reactions; v6 `StreamInfo.kbps`/`profile` and `Demand { main_kbps, lite_kbps }`; v7 room handover (`HandOver`, `HandoverReady`/`HandoverFailed`, `HandoverCancel`, `Moved`); v8 removed signals (pause requests) and allows audio on several subscriptions; v9 host approval for joins over the internet (`Waiting`, `RejectReason::Denied`); v10 codec sets (`Hello.codecs`, `RoomCodecs { codecs }`) with AV1, and pointer marks (`Point`, `Pointed`).

## Codecs

Every participant tells the host which codecs it decodes in hardware besides
H.264 (HEVC, AV1). The host announces what everyone decodes; presenters use the
best codec their GPU encodes from that set (AV1, then HEVC, then H.264), unless
limited in Configurações › Codificador. If the driver refuses the codec at
start, the presenter falls back to H.264 and announces it. AV1 is sent as a
low-overhead OBU stream with the sequence header before every keyframe.

## Handover (the host leaves, the room stays)

When the host leaves with participants in the room and picks "Passar a sala":

1. The host asks the participant with the lowest RTT to take over
   (`HostMessage::HandOver { address }`, the address the host reaches it at).
2. That participant opens a room on that address (its own port, certificate
   and secret) and answers `HandoverReady { invite }` (or `HandoverFailed`).
3. The host checks the new room is reachable from its side: a TLS handshake
   with the invite's address and certificate, without joining (`probe_room`).
   A firewall on the new host's PC would otherwise strand everyone.
4. The host sends `Moved { invite }` to everyone and closes. The new host's
   app adopts its room; every other participant joins the invite
   automatically, and whoever was sharing shares again.

Each candidate gets 10 s; on failure or timeout the host withdraws the
request (`HandoverCancel`, the candidate closes its room) and tries the next.
If nobody can take over, the room is closed as before. The invite travels
only inside the existing encrypted control channel to admitted participants.
Only a graceful leave hands the room over: if the host's PC drops, the room
ends. Rooms open over the internet are never handed over.

## Reconnection

On connection loss the viewer retries with backoff (0.5 → 8 s) for up to 60 s,
resuming its identity with the session token. Definitive endings (room closed,
removed, rejected, expired, unreachable) are reported instead of retried.

## Windows Firewall

"Liberar no Firewall" (create screen and Settings › Rede) adds an inbound UDP
allow rule for the Orbit executable on all profiles after one UAC prompt. It
covers the random ports of internet rooms too.

The first room triggers a Windows Defender Firewall prompt. Radmin VPN networks
are usually classified as **Public**, so allow Orbit on public networks too (or
mark the Radmin network as private). Without that, viewers time out with
"Não foi possível conectar".
