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

Process loopback requires Windows 11 or Windows 10 build 20348+. On older
Windows 10 builds the audio option is disabled with an explanation; Orbit never
falls back to system-wide loopback.
