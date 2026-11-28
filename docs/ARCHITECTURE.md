# Architecture

Orbit is a peer-to-peer screen-sharing application for Windows. Any
participant may share one screen; everyone chooses which screens to watch.
It is **not** a communication platform: no voice chat, no microphone capture, no
call controls. Participants talk elsewhere (e.g. Discord).

## Rooms with several screens

The host's process is the room: every participant connects only to the host.
A presenter (host or guest) encodes its screen once and, if it is a guest,
uploads it once to the host; the host relays each screen only to the
participants subscribed to it. Per subscriber the host picks the main or the
light encode (link quality, or the subscriber shows it as a small tile), and
it tells each presenter exactly which encodes somebody needs (`Demand`): a
screen nobody watches is captured for its local preview but not encoded or
uploaded. Relaying through the host keeps a weak uploader at one copy of its
stream (a mesh would make it upload one copy per viewer) and needs no extra
connections, invites or NAT traversal.

On the app side the same two pieces serve host and guests: `share.rs` (own
screen → `MediaSink` or `Uplink`) and `stage.rs` (watched screens: one decoder
per screen, audio of the focused screen only, focus or grid layout).

## Data flow

```
HOST                                                         VIEWER (×N, independent)
────                                                         ──────
WGC capture (BGRA, GPU) ─► D3D11 video processor ─► HW H.264 ─┐   QUIC stream per frame ─► reorder ─► MF H.264 (DXVA)
  (one source only)         scale + BT.709 NV12     MFT        │                               ─► NV12→RGBA at display size
                                                    encode     ├─► fan-out (encode ONCE)        ─► paced by PlayoutClock ─► Slint
WASAPI process loopback ─► timeline mixer ─► Opus ─────────────┘   QUIC datagrams ─► Opus (+FEC/PLC) ─► jitter buffer ─► WASAPI
  (selected apps only)       (QPC-aligned)    10 ms                                                    (audio = master clock)
```

Audio and video carry timestamps from the same QPC clock (WGC frame time and
WASAPI QPC position), so the viewer can align them; audio is the master clock,
video falls back to a wall clock when there is no audio.

## Crates

| Crate | Responsibility | Verified here |
|---|---|---|
| `orbit-core` | Validated domain types, media packet types, `PlayoutClock` | built + run |
| `orbit-config` | Typed TOML config, validation, atomic persistence | built + run |
| `orbit-security` | Room credentials, invites, TLS configs with certificate pinning, HMAC auth, admission limiter | built + run (loopback) |
| `orbit-network` | Wire protocol, framing with size limits, QUIC transport tuning, adapter discovery | built + run (loopback) |
| `orbit-session` | Host room (admission, roster, fan-out, congestion), viewer client (reorder, reconnect) | built + run (loopback) |
| `orbit-gpu` | Shared D3D11 device, video processor converter, readback, QPC clock | Windows type-check |
| `orbit-capture` | Monitor/window enumeration, Windows Graphics Capture, DRM black-frame probe | Windows type-check |
| `orbit-video` | Hardware H.264 MFT encoder, capability detection, paced host pipeline, preview | Windows type-check |
| `orbit-decoder` | MF H.264 decoder (DXVA), synchronized presenter | Windows type-check |
| `orbit-audio` | Process-loopback capture + mixer, Opus, WASAPI playback with jitter buffer | mixer + Opus run; WASAPI type-check |
| `app/orbit-desktop` | Slint UI + controller | UI rendered headlessly; controller type-check |

"Windows type-check" = compiled against the real `windows` crate bindings for
`x86_64-pc-windows-msvc`, but not executed. See *Known limitations*.

## Key decisions

**One D3D11 device, GPU end to end.** Capture surfaces, scaling, BGRA→NV12
conversion and encoding stay on the GPU. The only CPU copy on the viewer is the
final RGBA image handed to Slint, made at the displayed size (never above the
stream resolution).

**Hardware encode via Media Foundation.** NVENC, AMF and Quick Sync are all
exposed as hardware H.264 MFTs. The encoder on the same adapter (LUID) as the
D3D device wins, then the user's vendor preference. Peak-constrained VBR
(max = 1.5 × mean, ~1 s VBV), High profile, no B-frames, long GOP with
keyframes forced on demand (new viewer, loss recovery), at most one forced
keyframe per 500 ms.

**Pacing and freshness.** The pipeline ticks at the target rate, always takes
the newest captured frame (older ones are discarded), and encodes nothing when
the screen is static unless a keyframe is needed (it re-encodes the last image).

**Encode once, fan out, plus a light stream on demand.** Viewers share the
main encode. A viewer whose link cannot carry it is moved automatically to a
second, lighter encode (720p/540p30) whose bitrate adapts to the weakest such
viewer; it exists only while needed and never affects the others. The queue
toward each viewer is bounded by time (acknowledgement-based), so a slow link
never builds seconds of delay. The host UI shows "qualidade leve X Mbps" for
those viewers; the viewer gets a one-time notice.

**One QUIC stream per frame.** A late frame never blocks newer ones; the viewer
reorders (per-viewer contiguous numbering: gaps are always in transit), waits ≤2 s as a safety net, then resynchronizes on a keyframe.

**Audio allowlist only.** Process loopback in *include* mode on the root
process of each selected application (covers helper processes such as Chrome's
audio service). Exclude mode and system loopback are never used. Known
communication apps (Discord, WhatsApp, Teams, Zoom, …) cannot be selected.

**No implicit exposure.** The UDP listener exists only while a room is open,
bound to the host-selected adapter address, never `0.0.0.0`.

## Known limitations

1. **Not yet run on Windows.** Windows-specific crates compile against the real
   APIs but have not been executed. Expect first-run issues in COM/MF details
   (e.g. a driver rejecting an attribute); errors are logged to `orbit.log`.
2. **Windows 10 audio.** Process loopback is documented from build 20348 but
   works on updated Windows 10 2004+ (19041); there Orbit probes it once at
   startup. Without it, system audio of one output device is sent instead
   (see AUDIO_PIPELINE.md).
3. **Viewer presentation copy.** Decoded frames are converted on the GPU and
   read back once into Slint (≈ 8 MB/frame at 1080p). Zero-copy presentation
   (D3D11 ↔ OpenGL interop or a child swap chain) is a possible later
   optimization, to be decided by measurement.
4. **DRM.** Protected video is captured as black by Windows. Orbit detects a
   fully black source and warns the host; it never bypasses protection.
5. **Bandwidth.** Host upload ≈ bitrate × viewers. Radmin VPN / Tailscale relay
   paths may not sustain 20 to 35 Mbps; diagnostics show the measured values.
6. **Browser tabs.** Capturing Chrome's audio includes every tab of that Chrome,
   including a Discord web tab if one is open.
7. **Slint licensing.** Used under the Royalty-free license, which requires the
   "About Slint" attribution (shown in Settings › Aplicativo).
