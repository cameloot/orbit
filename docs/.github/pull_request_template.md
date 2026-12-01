## What changed

<!-- One or two sentences. Link the issue if there is one: Closes #123 -->

## Why

<!-- The problem this solves or what it improves. -->

## How I tested it

<!-- Windows version, GPU, number of PCs, network (Radmin, Tailscale, LAN...), and what you did. -->

## Screenshots or recording

<!--
Required for anything you can see or feel: UI, layout, animations, video or audio behavior, window handling.
Before and after is best. Drag images or a short video (GIF or MP4) into this box.
For network, video or audio changes, paste the relevant lines of orbit.log too.
Write "Not applicable" only if nothing visible or audible changed.
-->

## Checklist

- [ ] `cargo clippy --workspace --all-targets` has no warnings and the code is formatted with `cargo fmt`.
- [ ] I tried the change on Windows and described how above.
- [ ] New or changed interface text uses `@tr(...)` / `tr!(...)` and has its English line in `orbit-desktop.po`.
- [ ] No secrets in logs, no telemetry, no microphone, no remote control (see CONTRIBUTING.md).
- [ ] If the wire format changed, `PROTOCOL_VERSION` was bumped and docs/NETWORK.md updated.
