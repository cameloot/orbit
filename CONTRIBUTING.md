# Contributing to Orbit

Thanks for wanting to help. Orbit is a small project with a narrow goal, so this page is mostly about keeping it that way while still making room for good ideas. Portuguese is fine in issues and pull requests too.

## What fits the project

Orbit shares screens and the sound of the apps people choose, between friends, directly from PC to PC. Changes that make that faster, clearer, more reliable or more secure are welcome.

Some things are out of scope and pull requests adding them will be closed:

- Voice chat, microphone capture, push to talk or anything call-like.
- Remote control of another person's computer.
- Telemetry, analytics, accounts or a central server.
- Ways around DRM or other content protection.
- Capturing sound from anything other than what the sharer explicitly picked.

If you are not sure whether an idea fits, open an issue and ask before writing code.

## Before you start

For a typo or a small bug fix, just send the pull request. For anything bigger (a new feature, a change to the protocol, the UI layout or the network behavior), open an issue first and describe what you want to do. It saves both of us from a pull request that cannot be merged.

## Building

You need Windows 10 or 11, [rustup](https://rustup.rs) and the MSVC build tools. The Rust version is pinned in `rust-toolchain.toml` and installed automatically.

```powershell
cargo build -p orbit-desktop
cargo clippy --workspace --all-targets
```

Run the workspace tests (`cargo test --workspace --locked`) before submitting. Automated tests cover configuration, protocol and other platform-independent logic, but real-machine behavior also matters, so tell us how you tried it (see below). Testing with two PCs on a private network is ideal for anything that touches video, audio or the network; [docs/BUILD.md](docs/BUILD.md) has a checklist.

## Code guidelines

- Keep `cargo clippy` free of warnings and format with `cargo fmt`.
- `unsafe` is only allowed for Windows FFI, and every block needs a `// SAFETY:` comment saying why it is sound.
- No new dependencies without a good reason. Mention them in the pull request.
- Never log secrets: invites, room keys and session tokens stay out of logs and `Debug` output.
- Comments explain why, not what. Write them plainly and only where the code is not obvious.
- Interface text is written in Brazilian Portuguese in the source and wrapped for translation: `@tr("...")` in `.slint` files and `tr!("...")` in Rust. When you add or change a string, add its English version to `app/orbit-desktop/translations/en/LC_MESSAGES/orbit-desktop.po`.
- Changes to the wire format need a bump of `PROTOCOL_VERSION` and a note in [docs/NETWORK.md](docs/NETWORK.md).

## Pull requests

Keep each pull request about one thing. In the description, say what changed and why, and link the issue if there is one. The template asks for the rest:

- **How you tested it**: which Windows version, which GPU, how many PCs, what you did.
- **Screenshots or a short recording** for any change you can see or feel: UI, layout, animations, video quality, audio behavior, window handling. Before and after is best. A pull request with visual or behavioral changes and no demonstration will not be reviewed until one is added.
- **Logs** (`%APPDATA%\Orbit\orbit.log`) for changes to the network, video or audio pipeline, ideally with numbers from before and after.

## Review

Every pull request is reviewed by the maintainer before it is merged, and the maintainer decides what goes in. A pull request can be merged, sent back with requested changes, or closed if it does not fit the direction of the project. That is not a judgment of you or your work; it is how the project stays coherent. Please be patient, as this is maintained in spare time.

## License

By sending a contribution you agree that it is licensed under the [GPL-3.0](LICENSE), like the rest of the project.
