# Audio pipeline

Only audio from applications the host explicitly selects is transmitted. There
is no microphone, voice or call path in the product.

## Host

1. **Selection:** the create screen lists applications with audio sessions on
   any output device (helper processes attributed to their application).
   Communication apps are shown as blocked and cannot be selected. Selections
   are remembered by executable name.
2. **Capture:** for each selected application, its root process(es) are
   captured with WASAPI process loopback, `INCLUDE_TARGET_PROCESS_TREE`, 48 kHz
   stereo float (Windows converts/resamples). Every 2 s Orbit rescans, so an app
   opened after the broadcast started is picked up automatically.
3. **Mix:** each source FIFO is anchored to WASAPI QPC timestamps; output frames
   are cut on the QPC timeline 30 ms behind real time. Silent sources contribute
   silence, late sources slot in at the right time, clock drift cannot
   accumulate. A soft limiter prevents clipping when several sources overlap.
4. **Encode:** Opus, 10 ms frames, music mode, unconstrained VBR at the
   configured bitrate (96 to 256 kbps), in-band FEC.

## Viewer

1. **Decode:** Opus; missing packets are concealed (FEC from the next packet,
   else PLC), up to 5 per gap.
2. **Jitter buffer:** 50 ms target. Two underruns within 10 s deepen it by
   20 ms (up to 250 ms); two clean minutes give a step back. Latency above the
   target plus 40 ms is shed in 2 ms crossfaded cuts every 50 ms instead of
   one audible jump; the old hard bound (target + 100 ms) stays as a safety net.
3. **Render:** WASAPI shared mode, event driven, MMCSS "Pro Audio". Content
   volume applied in software. Follows changes of the default output device and
   recovers from device loss.
4. **Clock:** publishes the presentation time of the audible sample; video
   follows it.

## Platform requirement

Process loopback is documented for build 20348+ (Windows 11), but it also
works on updated Windows 10 2004+ (build 19041, as OBS uses it). From 19041
Orbit activates it once for its own process at startup (on a separate thread)
and uses per-app capture when that succeeds. Below 19041, or when the probe
fails, the option becomes "Transmitir o som do PC": loopback of one
output device, Windows' default unless the presenter picks another one in the
room form (an unplugged choice falls back to the default). Windows converts it to 48 kHz stereo; if a driver
refuses, Orbit converts the device format itself). Guards, so a conversation
never goes out:

- Every 2 s Orbit checks the audio sessions on that device. While a
  communication app (Discord, Teams, Zoom… the same list that is blocked in
  per-app mode) has a session there, the stream carries silence and the
  presenter sees a banner (not a toast) until the sound is back, telling them
  to move that app to another output device. If the check itself fails, it
  counts as "a communication app is there". The device list in the form
  already marks devices where a communication app plays.
- Orbit's own playback of other screens is muted while the captured device is
  the one Orbit plays through (the default), so nobody hears their own stream
  come back. Capturing another device leaves playback alone.
- The microphone is never involved: loopback only sees what is played.

The choice is explicit in the UI (the toggle is named after the PC's sound and
explains what goes), so nothing beyond what the presenter chose is sent.
