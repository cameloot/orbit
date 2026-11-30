# Orbit Handbook

Everything needed to pick Orbit back up after a break: what it is, the rules it follows, how the code is laid out, how the pieces talk, the numbers that tune it, and how a release goes out. When you come back to the project, send this file (plus the current zip or repo) at the start of the conversation.

Version when written: **0.21.0** (protocol 12).

---

## 1. Briefing for the assistant

### Who and how
- Maintainer: Celso ("JunK", GitHub `Cameloot`), Cat Mug Studio. Repo: https://github.com/Cameloot/orbit, GPL-3.0-only.
- Answer in **pt-BR, extremely short and direct**: no introductions, no repeating, only what matters.
- **No automated tests** in the project. Throwaway harnesses only, outside the repo (e.g. `/tmp`).
- **Ask before coding when there is a real trade-off.** Otherwise just do it.
- Code, comments and docs in **English**. UI text in **pt-BR** (the source string is the original), plus the English `.po`.
- Comments read naturally, **no em dashes**. Every script has **one header comment** explaining it.
- `unsafe` only for FFI, always with a `// SAFETY:` comment. Modules that need it opt in with `#![allow(unsafe_code)]`.
- Deliverable: a zip of the whole project (see §10) plus the PowerShell commands to apply, commit, tag and push.

### Hard product rules (never break)
1. Screen sharing plus the **screen's audio** only. **No voice chat, no microphone**, ever.
2. Only the audio the presenter explicitly chose is sent. **Communication apps** (Discord, Teams, Zoom, WhatsApp… see `COMMUNICATION_APPS` in `orbit-audio/src/lib.rs`) are never captured.
3. If the audio can't be isolated, **tell the user** instead of capturing more.
4. Never log secrets (invite, PIN, room secret, keys). No plaintext fallback. No telemetry. No remote control.
5. The host can remove anyone. No custom crypto (rustls/ring/rcgen only).
6. Don't circumvent DRM (protected windows show as protected).

### Secrets
- The update signing **secret key never enters the repo or the chat**. It lives only in the GitHub secret `ORBIT_UPDATE_KEY` and the maintainer's own backup. Never generate or regenerate it, and never tell him to run keygen again.
- The public key is committed at `app/orbit-desktop/assets/update-key.txt`: `ITkmLOkmt8IMGjJJH8NYosGv3HYBQ1DGscvpQOHyHow=`.
- In the sandbox that file may be empty. Zips **exclude** it, and the robocopy command uses `/XF update-key.txt`, so the real one in the repo is never overwritten.

### Where the maintainer's copies live
- Home PC: `C:\Users\Usuario\Desktop\orbit` (git clone). The old `Desktop\project-orbit` is **not** a repo; don't use it.
- Work PC: `C:\dev\orbit`.

---

## 2. What Orbit is

A P2P screen-sharing app for Windows 10/11 (64-bit), written in Rust:

| Piece | Choice |
|---|---|
| UI | Slint 1.19 (`.slint` files, `Orbit` global as the UI state) |
| Transport | QUIC (quinn 0.11) over TLS 1.3 (rustls 0.23, ring), self-signed room cert **pinned** by the invite |
| Capture | Windows Graphics Capture (WGC), D3D11 |
| Video encode | Media Foundation hardware MFTs: H.264, HEVC, AV1 (NVENC / AMF / QuickSync) |
| Video decode | Media Foundation / DXVA hardware decoders |
| Audio | WASAPI process loopback (per app) or endpoint loopback (older Windows 10), Opus 48 kHz stereo 10 ms frames |
| Networks | Private VPN (Radmin, Tailscale, ZeroTier…), LAN, or "também pela internet" (UPnP / NAT-PMP / IPv6 pinholes) |

A **host** creates a room and gets an invite (`orbit://…`). Guests paste it, connect over QUIC, prove the room secret, and can watch any shared screen. Several people can share at once (host decides, `PresentPolicy`). The host relays all media: guests upload their screen once to the host, and the host fans it out.

---

## 3. Repository layout

```
Cargo.toml                 workspace, version, shared deps
crates/
  orbit-core               shared types (video/audio settings, codecs, sync, display name)
  orbit-config             TOML config model, validation, store (%APPDATA%\Orbit\config.toml)
  orbit-security           invite, room credentials, certs + pinning, TLS config, rate limiting, update manifest signatures
  orbit-network            QUIC endpoints, wire protocol, framing, adapters, internet mode (UPnP/NAT-PMP)
  orbit-session            room logic: host (admission, relay), viewer (join, reconnect), links, reorder
  orbit-gpu                D3D11 device, video processor (scale/convert), readback
  orbit-capture            WGC capture sources and sessions
  orbit-video              MF encoder (H.264/HEVC/AV1) and the host video pipeline
  orbit-decoder            MF decoder and synchronized playback
  orbit-audio              capture (process/endpoint loopback), Opus, playback, leveler, mixer
app/orbit-desktop          the application (Rust controller + Slint UI + translations + assets)
tools/orbit-sign           update key creation and release manifest signing (used by CI)
tools/ui-preview           dev-only: renders every screen to PNG headlessly (excluded from workspace)
scripts/package.ps1        release build → dist\ (portable zip + Inno Setup installer + sha256)
scripts/installer.iss      Inno Setup script; scripts/installer/ has wizard images and about texts
.github/workflows          ci.yml (fmt, clippy, build on Windows) and release.yml (tag → draft release)
docs/                      ARCHITECTURE, NETWORK, SECURITY, AUDIO_PIPELINE, VIDEO_PIPELINE, BUILD, release-notes/
README.md / README.pt-BR.md, SECURITY.md, PRIVACY.md, CODE_SIGNING.md
```

---

## 4. Crates in detail

### orbit-core
- `video.rs`: `Resolution` (720p/1080p/Source), `FrameRate` (30/60/Source), `StreamProfile` (Balanced/Quality/Smooth), `VideoBitrate` (2–100 Mbps, presets 12/20/35), `Crop` (part of a monitor, min 160 px).
- `media.rs`: `VideoCodec` (H264/Hevc/Av1, `label()`), `CodecSet` (bitmask: HEVC=1, AV1=2), `AudioFormat::CONTENT` (48 kHz, 2 ch, 10 ms), `StreamInfo` (epoch, codec, size, fps, kbps, profile, audio, `marks_in_stream`, `pointing`), `Demand`.
- `encoder.rs`: `EncoderPreference` (Auto/NVENC/AMF/QuickSync), `CodecPreference` (Auto/Hevc/H264) with `pick(encode, room)`.
- `sync.rs`: A/V sync clock (extra delay steps of 20 ms, max 300 ms; video-only delay 40 ms).
- `display_name.rs`: validated name (max 32 chars). `APP_VERSION` from Cargo.

### orbit-config
`AppConfig { schema_version, profile, video, audio, network, playback, diagnostics, ui, startup, last_room }`, all `#[serde(default)]`. `validate()` checks ranges. File: `%APPDATA%\Orbit\config.toml` (max 64 KB; invalid files are kept aside for 14 days; the legacy dir `ProjectOrbit` is migrated). Notable fields:
- `audio.share_audio`, `audio.apps` (exe stems, max 16), `audio.system_device` (Windows endpoint id for older Windows 10).
- `network.internet_option` (shows "também pela internet").
- `last_room` (source key/title, crop, internet flag) for quick restart.

### orbit-security
- `invite.rs`: `Invite { addrs, pin, secret }`. Text form `orbit://` + base64. v2 = one address, v3 = up to 4 (`MAX_ADDRS`) with per-address flags (IPv6, explicit port). Default port 47800. Max 256 chars.
- `cert.rs`: `HostIdentity` (rcgen self-signed, name `orbit.room`), 12-byte `PIN_LEN` pin of the cert; `SavedRoom` (versioned bytes: cert, key, secret) for the "fixed room".
- `credential.rs`: `RoomSecret` (12 bytes).
- `auth.rs`: room auth tag = HMAC over the TLS exporter (`EXPORTER-orbit-room-auth-v1`), so the secret never crosses the wire.
- `tls.rs`: rustls configs, ALPN `orbit/1`, pinned verifier.
- `rate.rs`: per-IP admission limiter (burst 6, refill 2 s, block 120 s after 5 failures, 1024 entries).
- `update.rs`: `orbit-update.txt` manifest (version, file, sha256) signed with Ed25519, context `orbit-update-v1`.

### orbit-network
- `protocol.rs`: `PROTOCOL_VERSION = 12`. Messages below (§6).
- `framing.rs`: video header (stream, seq, pts, capture time, flags: keyframe / discontinuity / lite), audio header; max Opus packet 1275.
- `endpoint.rs`: quinn endpoints; `public_endpoint` for internet rooms (Retry address validation, max_incoming 64, retry token 10 s).
- `adapters.rs`: lists adapters, marks VPNs (radmin, tailscale, zerotier, hamachi, wireguard), `gateway_v4`.
- `internet.rs`: `open(local_v4, v6) -> Opened`: UPnP IGD first (1 h lease, renewed every 20 min, plus IPv6 pinholes), NAT-PMP fallback (own client, port 5351). Random external port 49152–65535.

### orbit-session
- `host.rs` (biggest file): admission (Hello → auth → Welcome / Reject), roster, approval of internet joiners, or of everyone with `HostSettings.approve_all` (`Waiting`, 90 s timeout, max 3 pending), pointing allowed per stream (enforced by the host), rate-limited log lines when internet attempts arrive, circuit breaker (30 public failures), max 8 public handshakes, internet invite cap 1 h, bans 24 h, resume window 120 s, keyframe requests (250 ms gap), presenter policy and handover, `point()` (rate 300 ms), per-viewer `ViewerStat`. Settings: `HostSettings { codecs, internet, saved, … }`. Events: `HostEvent` (Roster, Joined, Left, Stats, InviteChanged, StreamStarted/Stopped, Internet, JoinRequest…).
- `viewer.rs`: `connect_any` races the invite's addresses (300 ms stagger), reconnect backoff 0.5→8 s within 60 s, welcome timeout 6 s, approval wait 100 s; events (Waiting, Pointed…), `point()`, `room_codecs()`; uploads the guest's own screen.
- `link.rs`: per-connection rate controller: "main" vs "lite" (low-res tile stream 600–12000 kbps), probing, cut cooldowns.
- `sender.rs` (latency-bounded ordered send), `reorder.rs` (frame order, gap 2 s), `router.rs` (media to per-screen consumers).

### orbit-gpu
D3D11 device on the chosen adapter, video processor BGRA→NV12 BT.709 with scaling and crop (`source_rect`), readback for UI tiles.

### orbit-capture
WGC sessions for monitors and windows (3 pooled buffers), cursor toggle, yellow border off where possible, `MinUpdateInterval` on 24H2. `list_sources()` gives monitors and windows with thumbnails.

### orbit-video
- `encoder.rs`: async MF encoder, rate control, VBV 500 ms, GOP 10 s, AV1 sequence-header handling (`ensure_headers`), `encoder_codecs()` probes what the GPU encodes.
- `mf.rs`: helpers, `av1_obus`.
- `pipeline.rs`: capture → GPU scale/convert → encode main stream (+ optional lite stream), own preview (≤30 fps, viewport-sized, delivered through a `PreviewSink` fill callback), bitrate adaptation (cut every 500 ms, raise every 2 s, min 600 kbps; encoder rebuilt when it ignores bitrate changes ≥15%), stall detection 4 s, falls back to H.264 when an encoder refuses a codec.

### orbit-decoder
- `decoder.rs`: MF hardware decoders (H.264, HEVC, AV1 via `MFTEnumEx` + DXVA profile check).
- `lib.rs`: `decoder_codecs(gpu) -> (CodecSet, bool)`.
- `playback.rs`: decode ahead 40 ms, max 3 decoded, startup grace 3 s, discontinuity 1.5 s.

### orbit-audio
- `lib.rs`: `AudioCaptureConfig { apps, system, device, bitrate_kbps, epoch, clock_base_100ns }`, `AudioStats { blocked, active_sources, … }`, `AudioApp`, `OutputDevice { id, name, default, talk }`, `COMMUNICATION_APPS`, `is_communication_app`.
- `win/sessions.rs`: `windows_build()`, `process_loopback_supported()` (true on build ≥ 20348; probed once on 19041–20347; false below 19041), `list_audio_apps()`, `list_output_devices()`, `render_device(id)`, `communication_on_device(id)`, `is_default_render(id)`.
- `win/capture.rs`: per-app sources (`activate(pid)`, process tree) or one system source (`activate_system(device)`, AUTOCONVERTPCM, own `Converter` fallback). Mixer thread: rescans every 2 s, holds system audio back (silence) while a communication app has a session on that device, sets `SUPPRESS_PLAYBACK` when capturing the device Orbit plays through.
- `win/render.rs`: playback per screen, leveler, underrun handling, volume; gain 0 while `SUPPRESS_PLAYBACK`.
- `level.rs`: `Leveler` loudness balance (target 0.01 mean square, gain 0.25–2.0). `mixer.rs`: timestamp mixing. `codec.rs`: Opus.

---

## 5. The desktop app (`app/orbit-desktop`)

### Controller (Rust, `src/`)
| File | Role |
|---|---|
| `main.rs` | logging to `%APPDATA%\Orbit\orbit.log` (16 MB cap), start-up line with version and Windows build, warms the audio probe, builds the UI |
| `app.rs` | `App` state (`mode: Idle/Host/Viewer`, config, lists, timers, codecs), all UI callbacks (`on!(o, on_x, …)`), navigation, toasts/banners. `post(|app| …)` runs a closure on the UI thread from any thread |
| `host.rs` | creating/running a room as host: settings, internet status, join requests, codecs, fixed room, participant rows |
| `viewer.rs` | joining someone's room, participant rows, events |
| `share.rs` | own screen sharing (host or guest): `StreamChoice`, starting capture/encode/audio, stats lines, the blocked-audio banner, codec restarts |
| `stage.rs` | watched screens: tiles, focus/grid, decode/audio consumers, per-person volume memory (64), ping on tiles. `FramePool` recycles the RGBA frame buffers between the decode/preview threads and the tiles (`set_frame` hands the replaced picture back) |
| `room.rs` | shared room view pieces (`screen_cards`, status) |
| `lists.rs` | capture sources, adapters, audio apps or output devices for the forms |
| `forms.rs` | UI form ↔ typed config |
| `pointer.rs` | "Apontar": marks on tiles and an overlay window on the presenter's monitor. Windows 11: layered + capture exclusion. Windows 10 + monitor capture: drawn without exclusion, so it goes out in the stream; the share announces `marks_in_stream` and every tile then skips its own copy |
| `region.rs` | picking part of a monitor (crop) |
| `fixed_room.rs` | "Convite fixo": `fixed-room.bin`, DPAPI-protected `SavedRoom` |
| `update.rs` | checks GitHub releases on start and on demand, verifies the signed manifest, downloads and runs the installer |
| `report.rs` | "Copiar relatório": system info plus log tail (48 KB / 250 lines), no secrets |
| `shell.rs` | tray icon, global hotkey (Ctrl+Alt+O by default), single instance, notifications |
| `system.rs` | firewall rule "Orbit" (allowing also deletes every other inbound rule for the exe, e.g. block rules Windows leaves after a cancelled prompt), `firewall_issues()` (block rules, "block all inbound" on the current profile, third-party firewall via Security Center WMI; run off the UI thread), timer resolution, `keep_awake` |
| `floating.rs` | picture-in-picture floating window |
| `shortcuts.rs`, `sounds.rs`, `startup.rs`, `theme.rs`, `text.rs` (formatting, `initial`, `hue`), `i18n.rs`, `clipboard.rs` | small helpers |

### UI (`ui/`)
- `state.slint`: structs (`Participant`, `ScreenCard`, `Tile`, `AudioAppItem`, `JoinRequest`…) and the **`Orbit` global**: every property and callback the Rust side uses. Rust sets values with `ui.global::<Orbit>().set_x(...)` and listens with `on_x`.
- `theme.slint`: the `Theme` global (colors pushed from `theme.rs`, spacing, radii, `avatars` palette).
- `app.slint`: window, title bar, dialogs, screen switch.
- `screens/`: `welcome`, `home` (update pill), `create-room`, `join-room`, `room` (stage, tiles, sidebar, participants, join requests, internet status), `settings`, `help` (tabs "Dicas" / "Se der problema").
- `widgets/`: `controls`, `layout`, `pickers` (sources, audio apps / output devices), `region`, `video-fields`, `icon`.

### Translations
Write UI text in pt-BR with `@tr("…")` (Slint) or `tr!("…")` (Rust; also works with `const` strings). English lives in `translations/en/LC_MESSAGES/orbit-desktop.po` (embedded). Every new or changed string needs its msgid/msgstr there. A quick check for missing strings is to regex all `@tr("`/`tr!("` literals and compare with the `.po` msgids.

---

## 6. Protocol (v12)

Control messages are postcard-encoded on a QUIC control stream; media uses unidirectional streams with the `framing.rs` headers.

- **Client → host**: `Hello { name, version, auth, codecs, … }`, `RequestKeyframe`, `Report(ViewerReport)`, `Subscribe([Subscription])` (max 16), `Present(Option<StreamInfo>)`, `UploadLimited`, `HandoverReady/Failed`, `Leave`, `Point { stream, x, y }`, `AllowPointing(bool)`.
- **Host → client**: `Welcome`, `Reject(BadCredentials | Expired | RoomFull | Removed | InvalidName | UnsupportedVersion | Denied …)`, `Roster([PeerInfo])`, `StreamStarted/Stopped`, `Demand`, `KeyframeRequest`, `PresentDenied/Stopped/Policy`, `RoomCodecs(CodecSet)`, `Removed`, `Closing`, `HandOver/HandoverCancel/Moved`, `Waiting`, `Pointed`, `Pointing { stream, allowed }`.
- Limits: control message 16 KB, video frame 8 MB, 6 streams.
- **Any change to messages bumps `PROTOCOL_VERSION`**, and the release notes then say that older versions can't join.

---

## 7. Security model (short)
- The invite carries the addresses, the **cert pin** and the **room secret**. The TLS cert is pinned (no CA). Auth is an HMAC over the TLS exporter, so a man in the middle without the pin can't pass.
- Invites expire (15 min / 1 h / 4 h / 24 h; internet rooms max 1 h). "Novo" rotates the secret.
- Internet rooms: QUIC Retry, per-IP (IPv6 per /64) rate limiting, host approval for every joiner, circuit breaker.
- Fixed room: cert, key and secret stored with DPAPI (current Windows user only).
- Updates: Ed25519-signed manifest plus the installer's SHA-256; the key is in CI secrets only.
- Details: `docs/SECURITY.md`, `docs/NETWORK.md`.

---

## 8. Platform specifics (Windows 10 vs 11)
| Feature | Windows 11 | Windows 10 2004+ (19041), updated | Windows 10 older |
|---|---|---|---|
| Per-app audio (process loopback) | yes | yes if the start-up probe passes (`per-app audio probed on Windows 10 ok=…` in the log) | no: system audio of one output device, held back while a chat app plays there |
| Pointer overlay excluded from capture | yes | no (excluded windows still show black in capture): drawn without exclusion | same as 2004+ |
| Capture yellow border off | yes | no | no |

---

## 9. Key tuning numbers
See the `const` items at the top of each file. Most used:

| Where | Constant | Value |
|---|---|---|
| session/host | `TILE_KBPS` | 4000 |
| session/host | `APPROVAL_TIMEOUT` / `MAX_PENDING` | 90 s / 3 |
| session/host | `INTERNET_INVITE_MAX` | 1 h |
| session/viewer | `ADDRESS_STAGGER` | 300 ms |
| session/link | `LITE_MIN_KBPS` / `LITE_MAX_KBPS` | 600 / 12000 |
| video/pipeline | `MAIN_MIN_KBPS`, `MIN_KEYFRAME_GAP`, `STALL_AFTER` | 600, 1 s, 4 s |
| video/pipeline | lite thresholds 540/720/1080 | <1800 / ≥2500 / ≥6000 kbps |
| network/internet | `LEASE`, `RENEW_EVERY`, `PORT_RANGE` | 1 h, 20 min, 49152–65535 |
| audio/capture | `RESCAN_EVERY` | 2 s |
| audio/level | `MIN_GAIN`..`MAX_GAIN` | 0.25..2.0 |
| decoder/playback | `DECODE_AHEAD_US` | 40 ms |
| desktop/pointer | `SHOW_FOR` | 2.5 s |
| desktop/stage | `PEOPLE_VOLUMES` | 64 |

---

## 10. Building, checking, releasing

### On Windows (maintainer)
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p orbit-desktop --release
powershell -ExecutionPolicy Bypass -File scripts\package.ps1   # dist\ zip + installer
```

### In the assistant's Linux sandbox
- Toolchain: `export RUSTUP_TOOLCHAIN=stable`.
- Linux check: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all -- --check`.
- **Windows cross type-check** (no linking) needs `clang-cl-18`, `llvm-lib-18`, the `rust-src` component and a small env script. Recreate `~/.wincheck/env.sh`:
  ```sh
  export RUSTC_BOOTSTRAP=1
  export CC_x86_64_pc_windows_msvc=clang-cl-18
  export CXX_x86_64_pc_windows_msvc=clang-cl-18
  export AR_x86_64_pc_windows_msvc=llvm-lib-18
  export CFLAGS_x86_64_pc_windows_msvc="--target=x86_64-pc-windows-msvc /I$HOME/.wincheck/inc -Wno-error -Wno-implicit-function-declaration"
  export CMAKE_x86_64_pc_windows_msvc=$HOME/.wincheck/fakecmake
  ```
  `fakecmake` is a script that only does `exit 0`. `inc/` holds three stub headers: `assert.h` defines `assert(x)` as `((void)0)`; `stdlib.h` declares `_byteswap_*`, `abort`, `malloc`, `free`; `string.h` declares `memcpy`, `memset`, `memmove`, `memcmp`, `strlen`. Then:
  ```sh
  source ~/.wincheck/env.sh && cargo clippy -Zbuild-std=std,panic_abort --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings
  ```
- UI preview (PNG of every screen): `cd tools/ui-preview && CARGO_TARGET_DIR=$PWD/target cargo run --release -q -- /tmp/prev 1 [en]`. It builds its own fake state; new struct fields must be added there too.
- Zip for the maintainer:
  ```sh
  zip -qr orbit-X.Y.Z.zip project-orbit -x 'project-orbit/target/*' 'project-orbit/tools/ui-preview/target/*' 'project-orbit/preview/*' 'project-orbit/dist/*' 'project-orbit/app/orbit-desktop/assets/update-key.txt'
  ```

### Release checklist
1. Bump `version` in the root `Cargo.toml` (the lock follows on build).
2. Write `docs/release-notes/vX.Y.Z.md`: English then Português, the compatibility line ("0.19.x work together" or the protocol warning), and the footer `[Code signing policy](…/CODE_SIGNING.md) · [Privacy](…/PRIVACY.md)`.
3. Update the `.po`, then run clippy (both targets) and fmt.
4. Maintainer applies and pushes:
   ```powershell
   Expand-Archive "$env:USERPROFILE\Downloads\orbit-X.Y.Z.zip" "$env:TEMP\oXYZ" -Force
   robocopy "$env:TEMP\oXYZ\project-orbit" "C:\Users\Usuario\Desktop\orbit" /E /XD .git target /XF update-key.txt /NFL /NDL
   cd C:\Users\Usuario\Desktop\orbit
   git add -A; git commit -m "X.Y.Z: …"; git push
   git log --oneline -1          # confirm the new commit BEFORE tagging
   git tag vX.Y.Z; git push origin vX.Y.Z
   ```
5. `release.yml` checks that the tag matches `Cargo.toml` (a tag on the wrong commit fails: delete it with `git tag -d vX` and `git push origin :refs/tags/vX`, then retag), packages, signs `orbit-update.txt`, and creates a **draft** release. The maintainer reviews it and publishes.
6. Installed copies find the update on their next start (or with "Procurar atualização").

### Code signing (pending)
Applied to the **SignPath Foundation** (free for OSS; cert issued to "SignPath Foundation"; every release needs manual approval; MFA required). Azure Trusted Signing isn't available to individuals in Brazil. When it's approved, `release.yml` must submit `Orbit.exe` and the installer to SignPath, wait for approval, and only then compute the SHA-256 and sign `orbit-update.txt` from the **signed** installer. `CODE_SIGNING.md` and the README sections already describe the policy.

---

## 11. Reading a user's `orbit.log`
| Line | Meaning |
|---|---|
| `starting Orbit version=… windows_build=…` | version and OS build (22000+ is Windows 11) |
| `per-app audio probed on Windows 10 build=… ok=…` | whether Windows 10 got per-app audio |
| `hardware codecs decode=CodecSet(n) encode=CodecSet(n)` | 0 = H.264 only, 1 = +HEVC, 2 = +AV1, 3 = both |
| `hardware encoder ready encoder=… codec=… kbps=…` | encoder in use. Repeated `main encoder rebuilt` lines mean the driver ignores bitrate changes |
| `audio capture running sources=… system=…` | audio started (system=true means device loopback) |
| `system audio held back for a communication app app=…` / `system audio released` | the chat-app guard |
| `pointer mark received …`, `pointer overlay …` | pointing. The overlay lines say whether exclusion is used or why it failed |
| `internet join attempt reached Orbit` / `… answered the address check` | packets from outside arrive (if a friend tried and neither shows, the router or a firewall stops them) |
| `firewall keeps Orbit out block_rule=… block_all=…`, `another firewall is active firewall=…` | firewall problems found at start |
| `network rtt_ms … loss_pct … upload_limited` | link health |
| `playback … decoded_fps … late … audio_buffer_ms … underruns` | viewer side health |

---

## 12. Version history (recent)
- **0.18.0**: internet mode (UPnP / NAT-PMP / IPv6, Retry, approval), AV1, multi-address invites v3, protocol 10, pointing, crop, fixed room, help "Se der problema", keep screen awake.
- **0.19.0–0.19.2**: update check button, region, leveler, per-person volumes, Windows 10 system audio, README "Windows warning", "How the installer is made" and "Code signing policy" sections, CODE_SIGNING.md, PRIVACY.md.
- **0.19.3**: Windows 10 output-device choice, chat-app banner, shaped pointer fallback, OS error logging.
- **0.19.4**: per-app audio on Windows 10 2004+ (probe), colored avatars (`Theme.avatars`, `text::hue`), Windows build in the log.
- **0.19.5**: pointer overlay uses capture exclusion only on Windows 11 (on Windows 10 it showed as a black shape in the stream); this handbook.
- **0.20.0** (protocol 11): `StreamInfo.marks_in_stream` so Windows 10 marks aren't shown twice; recycled frame buffers for tiles and own preview.
- **0.21.0** (protocol 12): block pointing on your share (setting + room toggle, `AllowPointing`/`Pointing`), "Aprovar quem entrar" for private-network rooms, firewall diagnosis/repair (block rules, block-all, antivirus firewalls), internet attempt logging, solid red stop-sharing buttons (`ButtonKind.stop`, `IconButton.alert`), playback thread above normal priority.

## 13. Ideas not done yet
Pop-out tile window, text-sharp mode (for code/text), intra-refresh, connection test before creating a room, screenshot of a tile, richer tray menu, winget package.
