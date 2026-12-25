# Video pipeline

## Host

1. **Capture:** Windows Graphics Capture, free-threaded frame pool (2 buffers),
   BGRA. Cursor capture optional, yellow border disabled (Windows 11), secondary
   windows included (24H2). The pool is recreated when a captured window resizes.
2. **Convert/scale:** D3D11 video processor: BGRA (sRGB, full range) →
   NV12 BT.709 limited range, aspect-preserving letterbox into the encode size.
   Driver auto-processing (sharpening/denoise) is disabled for faithful output.
3. **Encode size:** the source aspect fitted inside the requested box
   (720p / 1080p / native), never upscaled, even dimensions.
4. **Encode:** hardware H.264 MFT (async), D3D11 surfaces in, Annex B out,
   SPS/PPS guaranteed on every IDR. Six NV12 surfaces in rotation. Quality
   preset at maximum, codec low-latency mode OFF (on AMF it selects the
   ultra-low-latency usage that caps bits per frame), 0.5 s VBV so keyframes
   stay small, forced keyframes at most once per second.
5. **Pacing:** driven by capture, not by a timer: each new frame is encoded
   as soon as it arrives if ≥ 85% of the frame interval has passed (a fixed
   timer drifts against the compositor and skips frames). WGC's
   `MinUpdateInterval` (Windows 11 24H2) is set to 90% of the interval, or
   2 ms for "Origem" to lift the compositor's 60 fps cap. Newest frame wins;
   static screens cost nothing; forced keyframes re-encode the last image.
6. **Probe:** once per second the frame is downscaled to 32×18 on the GPU; three
   fully black probes in a row raise the DRM warning.
7. **Preview** (optional): on-screen size (≤ encoded size), ≤ 30 fps, read
   back asynchronously (staging ring, `DO_NOT_WAIT`) so it never stalls the
   capture/encode device. The DRM probe uses the same non-blocking path.
8. **Source picker thumbnails:** one WGC snapshot per screen/window on a
   background thread (≤ 480×270), filled in progressively.

## Demand-driven encoding

The pipeline polls the room's demand every 0.5 s: `Demand { main_kbps,
lite_kbps }`. The main encode runs only while somebody receives it, at the
bitrate the weakest receiving link allows (applied live through `ICodecAPI`;
cuts within 0.5 s, raises at most every 2 s, never above the configured rate) (its surfaces are still
converted each frame, so a resumed keyframe shows the current image); the
light encode exists only while some light subscriber exists. With no demand
the screen is captured for the local preview and nothing is encoded.

## Light stream

Created on demand when the session reports viewers on weak links
(`Demand.lite_kbps`), checked every 0.5 s. Same captured frame,
second converter + encoder: 1920×1080 from 6 Mbps with the quality profile,
1280×720 from 2.5 Mbps, 960×540 below 1.8 Mbps
(hysteresis; a resolution change must be wanted for 15 s and the encoder must
have lived 45 s, so bitrate wobble never rebuilds it repeatedly), 30 fps (60
with Fluidez, which keeps motion over size), CBR. Bitrate changes are applied live through
`ICodecAPI` when the encoder allows it, otherwise by recreating the encoder
for changes ≥ 25%. Dropped 15 s after the last light viewer leaves it. If it
cannot be created, light viewers receive the main stream (with the time-bounded
queue still protecting them). The 5 s `video` log line includes `lite_fps`
and `lite_kbps`.

## Codecs (H.264 / HEVC)

The encoder and decoder support H.264 High and HEVC Main (8-bit 4:2:0),
both as Media Foundation hardware MFTs (NVENC, AMF, Quick Sync; DXVA decode).
Each participant reports in `Hello` whether it decodes HEVC in hardware
(Microsoft HEVC decoder present + GPU with the HEVC Main DXVA profile). The
host announces `RoomCodecs { hevc }` = everyone can; a sharer uses HEVC only
if that is true, its GPU has a hardware HEVC encoder and the user's setting is
"Automático". When the room capability changes, active shares restart with
the fitting codec (new epoch); viewers rebuild their decoder for it. Keyframes
always carry their parameter sets (SPS/PPS for H.264, VPS/SPS/PPS for HEVC).

## Rate control

CBR, no B-frames, keyframes every 10 s (plus on demand: joins, loss
recovery; each periodic keyframe is a bitrate spike weak links feel). VBV by
profile: Equilibrado 0.5 s, Qualidade máxima 1 s (detailed scenes borrow more
bits, so text and pixel art stay sharp), Fluidez 0.35 s.

Live bitrate changes go through `ICodecAPI`. Some drivers accept them and then
stop enforcing the rate: an RX 5600 XT kept sending 40 to 60 Mbps for a
17 Mbps target, which flooded every link and kept viewers bouncing between the
main and light streams. Each encoder's real output is compared with its target
every second; three seconds in a row above 1.5× (keyframes aside) after a live
change marks live changes as unreliable on that GPU. The encoder is rebuilt at
the target, and from then on rate changes rebuild it too (at least 15% apart,
cuts every 3 s at most, raises every 10 s).

## Viewer

1. **Reorder:** strict order per epoch. The host numbers frames per viewer at
   send time, so every gap is a frame still in transit (retransmission or a
   large keyframe) and is waited for; 2 to 3 s timeouts only guard against a
   broken link.
2. **Decode:** Microsoft H.264 decoder MFT with a DXGI device manager (DXVA
   hardware decoding), low-latency mode. Software decode is not used silently:
   if DXVA is unavailable the viewer is told.
   The decoder is never flushed: a repair keyframe resets it by itself, while
   a flush makes it allocate a new set of surfaces, which AMD systems were seen
   to accumulate. When the picture size changes or the decoder fails it is
   released and created again, together with everything that references its
   surfaces. A driver reset ends the playback so the screen is rebuilt on a
   new device.
3. **Convert:** NV12 (BT.709 limited) → RGBA at the on-screen size (capped at the
   stream size) with the video processor; display aperture (e.g. 1080 of 1088)
   respected.
4. **Just-in-time decode:** compressed frames wait in a queue (up to ~4 s)
   and are decoded only ~40 ms before they are due, with at most 3 decoded
   pictures alive. This absorbs the audio-sync delay (~100 ms) without dropping
   frames. (v0.4 decoded immediately into a 3-picture queue, which overflowed
   while waiting for the audio clock: the cause of the viewer stutter.)
5. **Present:** paced by `PlayoutClock` (audio master, wall clock fallback with
   adaptive delay); superseded frames are dropped and counted; latest-wins
   hand-off to the UI thread.

## Logs

Every 5 s `orbit.log` records `video` (host: capture/encode fps, encode ms,
kbps, drops, keyframes), `viewer link` (host: per-viewer RTT, loss, Mbps,
drops, viewer fps), `playback` (viewer: decoded/presented fps, decode ms, late,
pending, audio clock, resyncs, decoders created) and `network` (viewer: RTT, loss, Mbps, audio buffer).

## UI renderer

Skia on Direct3D (FemtoVG/OpenGL only as fallback): AMD's Windows OpenGL
driver handled the per-frame video texture poorly.

## Measurements exposed (diagnostics overlay, key D)

Host: capture fps, encode fps, encode latency, real bitrate, keyframes/s,
dropped frames, active encoder, per-viewer RTT / loss / throughput / drops.
Viewer: received Mbps, RTT, loss, decode fps and time, presented fps and size,
late frames, decoder, audio buffer/underruns/concealment.

No target (1080p60 etc.) is claimed until measured on real hardware.

## Adaptive playout delay

When video frames arrive after their presentation time while audio is the
master clock, the presenter grows a shared extra delay (+20 ms, at most once
per second, up to 300 ms). The audio renderer adds it to its jitter-buffer
target, so audio and video move later together and stay in sync. Base
targets: Baixa 40 ms, Equilibrada 100 ms, Estável 200 ms. After a minute with
no late frames the extra delay gives back one step, so a passing congestion
does not leave the room late for the rest of the session.
